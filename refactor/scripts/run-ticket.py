"""Start one local ticket worker under the Windows restricted-token sandbox."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit


PROJECT = Path(__file__).resolve().parents[2]
DESK = PROJECT.parent / ".local" / "lanxi-refactor-20261202"
TICKETS = ("A0", "B0", "C0")
HOSTS = {
    "A0": ["api.deepseek.com"],
    "B0": ["bigmodel.cn", "**.bigmodel.cn", "zcode.z.ai", "api.z.ai"],
    "C0": ["ark.cn-beijing.volces.com", "auth.openai.com", "chatgpt.com", "api.openai.com"],
}


def verify_boundary(work, state):
    for directory in (work, state):
        with tempfile.TemporaryFile(dir=directory) as probe:
            probe.write(b"ticket")
    protected = [PROJECT / "README.md", PROJECT / ".git" / "HEAD"]
    protected.extend(DESK / other / "README.md" for other in TICKETS if other != work.name)
    for path in protected:
        try:
            handle = os.open(path, os.O_WRONLY)
        except PermissionError:
            continue
        os.close(handle)
        raise RuntimeError(f"Sandbox permits writes outside ticket: {path}")


def tool_command(ticket, state, check):
    home = Path(os.environ["USERPROFILE"])
    if ticket == "B0":
        for key in ("ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ARK_API_KEY", "DEEPSEEK_API_KEY"):
            os.environ.pop(key, None)
        zcode = home / ".zcode" / "runtime" / "current" / "bin" / "zcode.mjs"
        node = Path(os.environ["LOCALAPPDATA"]) / "ZCodeCLI/runtime/node-v24.14.0/node.exe"
        cmd = [str(node), str(zcode)]
        os.environ["ZCODE_DATA_BASE_DIR"] = str(state)
        if check:
            return cmd + ["--version"]
        # Preserve the subscribed account in a private runtime outside every Git worktree.
        target = state / ".zcode" / "v2"
        target.mkdir(parents=True, exist_ok=True)
        for name in ("provider_config.json", "credentials.json", "credential-source"):
            src = home / ".zcode" / "v2" / name
            if src.is_file() and not (target / name).exists():
                shutil.copyfile(src, target / name)
        config = target / "provider_config.json"
        data = json.loads(config.read_text(encoding="utf-8-sig"))
        data["config"]["defaultModelSelection"]["modelId"] = "GLM-5.3-Flash"
        config.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
        return cmd + ["--mode", "yolo"]

    claude = home / ".local" / "bin" / "claude.exe"
    if check:
        return [str(claude), "--version"]
    if ticket == "A0":
        base, model = "https://api.deepseek.com/anthropic", "deepseek-flash"
        token = os.getenv("DEEPSEEK_API_KEY")
    else:
        base, model = "https://ark.cn-beijing.volces.com/api/coding", "deepseek-v4.1-flash"
        token = os.getenv("ARK_API_KEY")
        if not token:
            cfg = json.loads((home / ".claude/settings.json").read_text(encoding="utf-8-sig"))
            provider = cfg.get("env", {})
            if urlsplit(provider.get("ANTHROPIC_BASE_URL", "")).hostname == HOSTS[ticket][0]:
                token = provider.get("ANTHROPIC_AUTH_TOKEN") or provider.get("ANTHROPIC_API_KEY")
    if not token:
        raise RuntimeError(f"Missing provider credential for {ticket}")
    for key in list(os.environ):
        if key.startswith("ANTHROPIC_") or key in ("ARK_API_KEY", "DEEPSEEK_API_KEY"):
            del os.environ[key]
    os.environ.update(ANTHROPIC_BASE_URL=base, ANTHROPIC_AUTH_TOKEN=token,
                      CLAUDE_CONFIG_DIR=str(state / "claude"),
                      CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1")
    return [str(claude), "--setting-sources", "user", "--strict-mcp-config",
            "--permission-mode", "bypassPermissions", "--model", model, ticket_prompt(ticket)]


def ticket_prompt(ticket):
    return (f"只办理本副本 refactor/docs/工单/{ticket}.md。先读项目 AGENTS.md 和原单。"
            "按原单最新进度接单、执行或退修，记录证据；待审核时停止，不重复已完成步骤。"
            "本启动方式由沙箱保护 .git；交付时写出基线 SHA、变更及新增文件清单和文件 SHA-256。"
            "负责人按清单封存候选提交并复验。不要写 .git、推送、合并或发布。")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ticket", choices=TICKETS)
    parser.add_argument("--check", action="store_true", help="test filesystem access and CLI version")
    parser.add_argument("--terminal-check", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    work = DESK / args.ticket
    state = DESK / ".runtime" / args.ticket
    if not (work / ".git").is_dir() or work.resolve() != work:
        raise RuntimeError(f"Invalid ticket worktree: {work}")
    state.mkdir(parents=True, exist_ok=True)
    if state.resolve() != state:
        raise RuntimeError("Invalid runtime directory")
    if os.environ.pop("LANXI_TICKET_SANDBOX_CHILD", "") == "1":
        os.chdir(work)
        verify_boundary(work, state)
        for name in ("TEMP", "TMP", "TMPDIR"):
            os.environ[name] = str(state)
        cmd = tool_command(args.ticket, state, False)
        if args.check:
            cmd = tool_command(args.ticket, state, True)
        if args.terminal_check:
            cmd = [sys.executable, "-I", "-c",
                   "assert input()=='input-check'; print('PTY-CHECK-OK',flush=True)"]
        if not args.check:
            if not os.environ.get("LANXI_TICKET_CHANNEL"):
                raise RuntimeError("Start ticket-terminal.cjs from the VS Code terminal")
            cmd = ["node.exe", str(Path(__file__).with_name("ticket-terminal.cjs")), "--child", *cmd]
        print(f"{args.ticket}: write boundary verified", flush=True)
        return subprocess.call(cmd)

    def quoted(path):
        return json.dumps(str(path), ensure_ascii=False)

    # Resolve the sandbox from the maintainer directory. Only this worker and its
    # private runtime are writable; the launcher itself stays in the read-only project.
    writable = (work, state)
    fs = '{ ":root"="read", ' + ", ".join(quoted(p) + '="write"' for p in writable) + " }"
    domains = ", ".join(quoted(host) + '="allow"' for host in HOSTS[args.ticket])
    cmd = ["codex", "sandbox", "-C", str(PROJECT), "-P", "ticket",
           "-c", "permissions.ticket.filesystem=" + fs,
           "--enable", "network_proxy", "-c", "permissions.ticket.network.enabled=true",
           "-c", "permissions.ticket.network.domains={ " + domains + " }",
           "--", sys.executable, "-I", str(Path(__file__).resolve()), *sys.argv[1:]]
    return subprocess.call(cmd, env={**os.environ, "LANXI_TICKET_SANDBOX_CHILD": "1"})


if __name__ == "__main__":
    sys.exit(main())
