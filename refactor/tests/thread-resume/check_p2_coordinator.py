"""Run two Rust outboxes against isolated Go and PostgreSQL processes."""

import argparse
from contextlib import contextmanager
import json
from pathlib import Path
import socket
import subprocess
import tempfile
import time


def command(*args):
    result = subprocess.run(list(map(str, args)), capture_output=True, text=True,
                            encoding="utf-8", timeout=30)
    if result.returncode != 0:
        raise RuntimeError(result.stderr or result.stdout)
    return result.stdout


@contextmanager
def process(log, *args, stop=None):
    with log.open("wb") as output:
        child = subprocess.Popen(list(map(str, args)), stdout=output, stderr=subprocess.STDOUT)
        try:
            yield child
        finally:
            if child.poll() is None:
                if stop:
                    command(*stop)
                else:
                    child.terminate()
                child.wait(timeout=10)


def wait_for(child, condition):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline and child.poll() is None:
        if value := condition():
            return value
        time.sleep(0.2)
    raise RuntimeError("test service did not become ready")


def run(args):
    root = Path(tempfile.mkdtemp(prefix="lanxi-p2-wire-", dir=args.work)).resolve()
    print(f"isolated test files: {root}", flush=True)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    pgdata = root / "pg"
    db = f"postgres://postgres@127.0.0.1:{port}/postgres?sslmode=disable"
    command(args.pgbin / "initdb.exe", "-D", pgdata, "-U", "postgres",
            "-A", "trust", "-E", "UTF8", "--no-locale")
    stop = (args.pgbin / "pg_ctl.exe", "stop", "-D", pgdata, "-m", "fast", "-w")
    pglog = root / "pg.log"
    with process(pglog, args.pgbin / "postgres.exe", "-D", pgdata,
                 "-h", "127.0.0.1", "-p", port, stop=stop) as pg:
        wait_for(pg, lambda: "ready to accept connections" in pglog.read_text(errors="replace"))
        command(args.server, "migrate", "-database-url", db)
        admin = (args.server, "admin")
        command(*admin, "create-workspace", "-database-url", db, "-tenant", "tenant_default",
                "-workspace", "workspace_W", "-branch", "main", "-quota-bytes", "100000000")
        for key in "AB":
            command(*admin, "create-device", "-database-url", db, "-tenant", "tenant_default",
                    "-device", f"device_{key}", "-workspace", "workspace_W", "-token", f"token-{key}")
        address = root / "address"
        with process(root / "server.log", args.server, "serve", "-database-url", db,
                     "-objects-dir", root / "objects", "-listen", "127.0.0.1:0",
                     "-address-file", address) as server:
            url = wait_for(server, lambda: address.read_text().strip() if address.exists() else None)
            check_clients(args.sync, root, url)


def check_clients(sync, root, url):
    for key in "AB":
        (root / key).mkdir()
        command(sync, "init", "--project-dir", root / key, "--device-id", f"device_{key}",
                "--server-url", url, "--workspace-id", "workspace_W", "--token", f"token-{key}")

    def cli(key, *args):
        return json.loads(command(sync, "conversation", *args, "--project-dir", root / key, "--json"))

    send = cli("A", "send", "--thread-id", "p2-source", "--item-id", "m1", "--content", "hello")["send"]
    assert send["mirror_status"] == "confirmed" and send["mirror_seq"] == 1, send
    pull = cli("B", "sync")["report"]
    assert pull["events_applied"] == 1, pull
    assert cli("B", "sync")["report"]["events_applied"] == 0

    summary = root / "summary.md"
    summary.write_bytes(b"# Session summary\n")
    target = cli("A", "send", "--thread-id", "p2-target", "--item-id", "s1",
                 "--content", summary.read_text())["send"]
    assert target["mirror_status"] == "confirmed", target
    removed = cli("A", "delete", "--thread-id", "p2-source", "--deletion-id", "d1",
                  "--summary-file", summary, "--target-thread-id", "p2-target",
                  "--target-item-id", "s1")["deletion"]
    assert removed["acked"], removed
    recovered = cli("B", "sync")["report"]
    assert recovered["tombstones_applied"] == recovered["tombstones_acked"] == 1, recovered
    assert cli("B", "messages", "--thread-id", "p2-source")["messages"] == []
    assert cli("B", "sync")["report"]["tombstones_acked"] == 0
    print("P2 real PostgreSQL coordinator passed replay, offline deletion and cleanup receipts")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("pgbin", "server", "sync", "work"):
        parser.add_argument(f"--{name}", type=lambda path: Path(path).resolve(), required=True)
    run(parser.parse_args())
