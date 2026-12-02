"""Start one local ticket worker under the Windows restricted-token sandbox."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from urllib.parse import urlsplit
from uuid import uuid4


PROJECT = Path(__file__).resolve().parents[2]
DESK = PROJECT.parent / ".local" / "lanxi-refactor-20261202"
TICKETS = ("A0", "B0", "C0", "A2", "B2", "C2", "A3", "B3", "C3")
DEEPSEEK_BASE = "https://api.deepseek.com/anthropic"
DEEPSEEK_HOST = urlsplit(DEEPSEEK_BASE).hostname
HOSTS = {
    "A0": [DEEPSEEK_HOST],
    "B0": [DEEPSEEK_HOST],
    "C0": [DEEPSEEK_HOST, "auth.openai.com", "chatgpt.com", "api.openai.com"],
    "A2": [DEEPSEEK_HOST],
    "B2": [DEEPSEEK_HOST],
    "C2": [DEEPSEEK_HOST],
    "A3": [DEEPSEEK_HOST],
    "B3": [DEEPSEEK_HOST],
    "C3": [DEEPSEEK_HOST],
}


def verify_boundary(work, state):
    for directory in (work, state):
        probe_path = directory / (".ticket-write-check-" + uuid4().hex)
        try:
            with probe_path.open("xb") as probe:
                probe.write(b"ticket")
        except OSError as error:
            raise RuntimeError(f"Ticket sandbox cannot create a write probe in {directory}") from error
        probe_path.unlink()
    git_entry = PROJECT / ".git"
    protected = [PROJECT / "README.md", git_entry if git_entry.is_file() else git_entry / "HEAD"]
    protected.extend(
        DESK / other / "README.md" for other in TICKETS
        if other != work.name and (DESK / other / "README.md").is_file()
    )
    for path in protected:
        try:
            handle = os.open(path, os.O_WRONLY)
        except PermissionError:
            continue
        os.close(handle)
        raise RuntimeError(f"Sandbox permits writes outside ticket: {path}")


def tool_command(ticket, state, check):
    home = Path(os.environ["USERPROFILE"])
    claude = home / ".local" / "bin" / "claude.exe"
    if check:
        return [str(claude), "--version"]
    token = os.getenv("DEEPSEEK_API_KEY")
    settings = home / ".claude" / "settings.json"
    if not token and settings.is_file():
        provider = json.loads(settings.read_text(encoding="utf-8-sig")).get("env", {})
        if provider.get("ANTHROPIC_BASE_URL", "").rstrip("/") == DEEPSEEK_BASE:
            token = provider.get("ANTHROPIC_AUTH_TOKEN") or provider.get("ANTHROPIC_API_KEY")
    if not token:
        raise RuntimeError(f"Missing provider credential for {ticket}")
    for key in list(os.environ):
        if key.startswith("ANTHROPIC_") or key in ("ARK_API_KEY", "DEEPSEEK_API_KEY"):
            del os.environ[key]
    os.environ.update(ANTHROPIC_BASE_URL=DEEPSEEK_BASE, ANTHROPIC_AUTH_TOKEN=token,
                      CLAUDE_CONFIG_DIR=str(state / "claude"),
                      CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1")
    return [str(claude), "--setting-sources", "user", "--strict-mcp-config",
            "--permission-mode", "bypassPermissions", "--model", "deepseek-flash", ticket_prompt(ticket)]


def ticket_prompt(ticket):
    return (f"只办理本副本 refactor/docs/工单/{ticket}.md。先读项目 AGENTS.md 和原单。"
            "按原单最新进度接单、执行或退修，记录证据；待审核时停止，不重复已完成步骤。"
            "本启动方式由沙箱保护 .git；交付时写出基线 SHA、变更及新增文件清单和文件 SHA-256。"
            "负责人按清单封存候选提交并复验。不要写 .git、推送、合并或发布。")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("ticket", choices=TICKETS)
    parser.add_argument("--check", action="store_true", help="test filesystem access and CLI version")
    parser.add_argument("--batch", action="store_true", help="execute the assigned ticket without a terminal")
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
        if args.terminal_check:
            cmd = [sys.executable, "-I", "-c",
                   "assert input()=='input-check'; print('PTY-CHECK-OK',flush=True)"]
        else:
            cmd = tool_command(args.ticket, state, args.check)
        if args.batch and not args.check:
            cmd[1:1] = ["-p", "--output-format", "json"]
        elif not args.check:
            if not os.environ.get("LANXI_TICKET_CHANNEL"):
                raise RuntimeError("Start ticket-terminal.cjs from the VS Code terminal")
            cmd = ["node.exe", str(Path(__file__).with_name("ticket-terminal.cjs")), "--child", *cmd]
        print(f"{args.ticket}: write boundary verified", flush=True)
        return subprocess.call(cmd, stdin=subprocess.DEVNULL if args.batch else None)

    def quoted(path):
        return json.dumps(str(path), ensure_ascii=False)

    # Resolve the sandbox from the maintainer directory. Only this worker and its
    # private runtime are writable; the launcher itself stays in the read-only project.
    writable = (work, state)
    fs = '{ ":root"="read", ' + ", ".join(quoted(p) + '="write"' for p in writable) + " }"
    hosts = HOSTS[args.ticket]
    if args.batch:
        registries = {"A": ["index.crates.io", "static.crates.io"],
                      "B": ["proxy.golang.org", "sum.golang.org", "storage.googleapis.com"],
                      "C": ["registry.npmjs.org"]}
        hosts = [*hosts, *registries[args.ticket[0]]]
    domains = ", ".join(quoted(host) + '="allow"' for host in hosts)
    npm_codex = Path(os.environ.get("APPDATA", "")) / "npm/node_modules/@openai/codex"
    codex = shutil.which("codex.exe") or next(npm_codex.glob("**/codex.exe"), None)
    if not codex:
        raise RuntimeError("Cannot find the Codex executable for the ticket sandbox")
    cmd = [str(codex), "sandbox", "-C", str(PROJECT), "-P", "ticket",
           "-c", "permissions.ticket.filesystem=" + fs,
           "--enable", "network_proxy", "-c", "permissions.ticket.network.enabled=true",
           "-c", "permissions.ticket.network.domains={ " + domains + " }",
           "--", sys.executable, "-I", str(Path(__file__).resolve()), *sys.argv[1:]]
    return subprocess.call(cmd, env={**os.environ, "LANXI_TICKET_SANDBOX_CHILD": "1"})


if __name__ == "__main__":
    sys.exit(main())
