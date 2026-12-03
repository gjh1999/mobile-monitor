"""Drive the persistent Rust outbox from the desktop's existing Codex connection."""

import json
import os
import subprocess
import sys
from collections import Counter
from pathlib import Path
from threading import Lock

from rpc_errors import RPCError, RPCNotSent
from universal_rpc import send_user_message

_bridge_lock = Lock()


def outbox_location(settings):
    bundle = getattr(sys, "_MEIPASS", None)
    configured = settings.get("executable")
    binary = Path(configured) if configured else Path(bundle, "lanxi-sync.exe") if bundle else None
    project = Path(settings["projectDir"])
    if not binary or not binary.is_absolute() or not binary.is_file():
        raise ValueError("本机会话同步引擎不可用。")
    if not project.is_absolute() or not (project / ".lanxi-sync" / "config.json").is_file():
        raise ValueError("本机项目尚未初始化会话同步引擎。")
    return binary, project


def send_from_outbox(settings, rpc, thread, operation, text, *, active_turn, guard):
    with _bridge_lock:
        return _send(settings, rpc, thread, operation, text, active_turn=active_turn, guard=guard)


def _send(settings, rpc, thread, operation, text, *, active_turn, guard):
    binary, project = outbox_location(settings)

    args = [str(binary), "conversation", "send", "--native-stdio", "--json", "--project-dir", str(project),
            "--thread-id", thread, "--item-id", operation]
    process = subprocess.Popen(
        args,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        text=True, encoding="utf-8", creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    callback_error = None
    dispatched = False
    try:
        process.stdin.write(json.dumps({"content": text}, ensure_ascii=False) + "\n")
        process.stdin.flush()
        frame = json.loads(process.stdout.readline())
        if "native_request" in frame:
            request = frame["native_request"]
            if request != {"operation": "deliver", "thread_id": thread, "item_id": operation, "content": text}:
                raise ValueError("会话同步引擎返回了不匹配的发送请求。")
            dispatched = True
            try:
                accepted = send_user_message(rpc, thread, operation, text, active_turn=active_turn, guard=guard)
                turn = active_turn or (accepted or {}).get("turn", {}).get("id")
                response = {"state": "confirmed", "turn_id": turn}
            except (RPCNotSent, RPCError, ValueError) as error:
                callback_error = error
                response = {"state": "pending"}
            except Exception:
                response = {"state": "unknown"}
            process.stdin.write(json.dumps(response) + "\n")
            process.stdin.flush()
            frame = json.loads(process.stdout.readline())
        if process.wait(timeout=5):
            raise OSError("会话同步进程未返回有效结果。")
    except (OSError, ValueError) as error:
        if dispatched:
            raise OSError("原生发送结果未确认。") from error
        raise ValueError("会话同步未能保存发送内容。") from error
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
        process.stdin.close()
        process.stdout.close()

    if callback_error:
        raise callback_error
    result = frame["send"]
    if not result["persisted"]:
        raise ValueError("会话同步未能保存发送内容。")
    if result["status"] == "pending":
        raise RPCNotSent("消息仍在本地发件箱等待发送。")
    if result["status"] != "confirmed":
        raise OSError("原生发送结果未确认。")
    return {"turn": {"id": frame.get("native_turn_id")}}


def run_mirror(stop, read_settings, publish_threads=None):
    """Retry coordinator sync without access to the native writer."""
    while not stop.is_set():
        if _bridge_lock.acquire(blocking=False):
            try:
                settings = read_settings()
                if settings:
                    binary, project = outbox_location(settings)
                    result = subprocess.run(
                        [str(binary), "conversation", "sync", "--json", "--project-dir", str(project)],
                        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, encoding="utf-8",
                        timeout=5, check=True, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
                        env={key: value for key, value in os.environ.items()
                             if key not in ("LANXI_NATIVE_BRIDGE", "LANXI_NATIVE_BRIDGE_SCRIPT")},
                    )
                    if publish_threads:
                        declared = set(settings.get("threads", ()))
                        rows = json.loads(result.stdout)["status"]["threads"]
                        publish_threads([
                            {"id": row["thread_id"], "cwd": str(project)}
                            for row in rows if not row["deleted"] and row["thread_id"] in declared
                        ])
                elif publish_threads:
                    publish_threads([])
            except (OSError, ValueError, TypeError, KeyError, subprocess.SubprocessError):
                pass
            finally:
                _bridge_lock.release()
        stop.wait(15)


def merge_projected_messages(settings, thread, history):
    """Add confirmed mirror bubbles while keeping the native timeline authoritative."""
    try:
        binary, project = outbox_location(settings)
        result = subprocess.run(
            [str(binary), "conversation", "messages", "--project-dir", str(project), "--thread-id", thread, "--json"],
            capture_output=True, encoding="utf-8", timeout=2, check=True,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        mirrored = json.loads(result.stdout)["messages"]
    except (OSError, ValueError, TypeError, KeyError, subprocess.SubprocessError):
        return history

    native = history.get("messages", [])
    by_id = {row.get("id"): row for row in native if row.get("id")}
    def signature(row):
        return row.get("turnId"), row.get("role"), row.get("text")

    occurrences = Counter(signature(row) for row in native if row.get("turnId"))
    additions = []
    for row in mirrored:
        if row["kind"] != "message" or row["role"] not in {"user", "assistant"} or row["status"] not in {"confirmed", "completed"}:
            continue
        item = {
            "role": row["role"], "text": row["content"], "time": row["timestamp"],
            "id": row["item_id"], "turnId": row["turn_id"],
        }
        duplicate = by_id.get(item["id"])
        key = signature(duplicate or item)
        matched = occurrences[key] > 0
        if matched:
            occurrences[key] -= 1
        if not duplicate and not matched:
            additions.append(item)
    if not additions:
        return history
    return {**history, "messages": sorted([*native, *additions], key=lambda row: row.get("time") or 0)}
