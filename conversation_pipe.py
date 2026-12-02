"""Drive the persistent Rust outbox from the desktop's existing Codex connection."""

import json
import subprocess
import sys
from pathlib import Path

from rpc_errors import RPCError, RPCNotSent
from universal_rpc import send_user_message


def send_from_outbox(settings, rpc, thread, operation, text, *, active_turn, guard):
    bundle = getattr(sys, "_MEIPASS", None)
    configured = settings.get("executable")
    binary = Path(configured) if configured else Path(bundle, "lanxi-sync.exe") if bundle else None
    project = Path(settings["projectDir"])
    if not binary or not binary.is_absolute() or not binary.is_file():
        raise ValueError("本机会话同步引擎不可用。")
    if not project.is_absolute() or not (project / ".lanxi-sync" / "config.json").is_file():
        raise ValueError("本机项目尚未初始化会话同步引擎。")

    process = subprocess.Popen(
        [str(binary), "conversation", "send", "--native-stdio", "--json", "--project-dir", str(project),
         "--thread-id", thread, "--item-id", operation],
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
