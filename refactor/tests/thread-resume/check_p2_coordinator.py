"""Run two Rust outboxes against isolated Go and PostgreSQL processes."""

import argparse
from contextlib import ExitStack, contextmanager
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import shutil
import socket
import ssl
import subprocess
import tempfile
from threading import Event, Thread
import time
import sys
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from check_p2_native import (
    dispatch_message, local_version, prepare_retirement_summary,
    UniversalRPC, verified_summary_event,
)
from p2_native_bridge import wait_for_idle
from run_c0_thread_resume import FixtureHandler, PROMPT_A, write_codex_config
from personal_sync import PersonalSync, save_retirement_summary
from coordination_client import ControlClient


def command(*args):
    result = subprocess.run(list(map(str, args)), capture_output=True, text=True,
                            encoding="utf-8", timeout=30)
    if result.returncode != 0:
        raise RuntimeError(result.stderr or result.stdout)
    return result.stdout


@contextmanager
def process(log, *args, stop=None, cwd=None, env=None):
    with log.open("wb") as output:
        child = subprocess.Popen(list(map(str, args)), stdout=output, stderr=subprocess.STDOUT,
                                 cwd=cwd, env=env)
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
        with ExitStack() as resources, process(root / "server.log", args.server, "serve", "-database-url", db,
                     "-objects-dir", root / "objects", "-listen", "127.0.0.1:0",
                     "-address-file", address, "-manifest-page-size", 1 if args.p3_handoff else 1000) as server:
            url = wait_for(server, lambda: address.read_text().strip() if address.exists() else None)
            if args.https_cert:
                url = resources.enter_context(https_fixture(url, args.https_cert, args.https_key))
            check_r51_file_entry(args.sync, root, url, args.qt)
            if args.exe:
                check_packaged_file_entry(args.sync, root, args.exe)
                return
            if args.p3_handoff:
                if args.codex:
                    with ThreadingHTTPServer(("127.0.0.1", 0), FixtureHandler) as model:
                        Thread(target=model.serve_forever, daemon=True).start()
                        try:
                            check_handoff(args.sync, root, url, args.codex, model.server_port)
                        finally:
                            model.shutdown()
                else:
                    check_handoff(args.sync, root, url)
                return
            with ThreadingHTTPServer(("127.0.0.1", 0), FixtureHandler) as model:
                Thread(target=model.serve_forever, daemon=True).start()
                try:
                    check_clients(args.sync, root, url, model.server_port, qt=args.qt)
                    if args.p3_approvals:
                        from check_p3_approvals import run as check_approvals
                        project = root / "A"
                        lease = json.loads(command(args.sync, "lease", "acquire",
                                                   "--project-dir", project, "--json"))["lease"]
                        client = ControlClient({"url": url, "device": "device_A", "projects": {
                            "workspace_W": {"path": str(project)},
                        }}, "token-A")
                        approval_root = root / "p3-approvals"
                        approval_root.mkdir()
                        check_approvals(approval_root, model.server_port, client, lease, qt=args.qt, sync=args.sync)
                        if args.qt:
                            check_combined_rollback(args.sync, root, project, client, lease)
                finally:
                    model.shutdown()
            if args.p3_backup:
                snapshot = backup_get(url, "/api/v1/workspaces/workspace_W/manifest")
                ledger = json.loads((root / "combined-rollback/manifest.json").read_text(encoding="utf-8"))
                paths = [
                    "/api/v1/workspaces/workspace_W/manifest?snapshot_id=" + snapshot["snapshot_id"],
                    "/api/v1/workspaces/workspace_W/events?stream=files&after_seq=0",
                    "/api/v1/conversations?workspace_id=workspace_W",
                ]
                for row in ledger["approvals"]:
                    paths.append(f"/api/v1/workspaces/workspace_W/approvals/{row['request_id']}/decision/{row['decision_id']}")
                for row in ledger["tombstones"]:
                    paths.append(f"/api/v1/conversations/{row['thread_id']}/deletions/{row['deletion_id']}?workspace_id=workspace_W")
                expected = {path: backup_get(url, path) for path in paths}
    if args.p3_backup:
        check_server_backup(args, root, snapshot, expected)


def backup_get(url, path, binary=False):
    with urlopen(Request(url + path, headers={"Authorization": "Bearer token-A"}), timeout=10) as response:
        return response.read() if binary else json.load(response)


@contextmanager
def https_fixture(upstream, cert, key):
    """Terminate TLS in the isolated fixture using a caller-supplied localhost certificate."""
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.load_cert_chain(cert, key)

    class Relay(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def forward(self):
            length = int(self.headers.get("Content-Length", "0"))
            body = self.rfile.read(length) if length else None
            request = Request(upstream + self.path, data=body, method=self.command, headers={
                key: self.headers[key] for key in ("Authorization", "Content-Type") if key in self.headers
            })
            try:
                response = urlopen(request, timeout=15)
            except HTTPError as error:
                response = error
            with response:
                content = response.read()
                self.send_response(response.status)
                self.send_header("Content-Type", response.headers.get("Content-Type", "application/json"))
                self.send_header("Content-Length", str(len(content)))
                self.end_headers()
                self.wfile.write(content)

        do_GET = do_POST = do_PUT = forward

    with ThreadingHTTPServer(("127.0.0.1", 0), Relay) as relay:
        relay.socket = context.wrap_socket(relay.socket, server_side=True)
        thread = Thread(target=relay.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"https://localhost:{relay.server_port}"
        finally:
            relay.shutdown()
            thread.join()


def check_server_backup(args, root, snapshot, expected):
    from hashlib import sha256

    backup = root / "backup-transfer"
    backup.mkdir()
    assert not (root / "pg/postmaster.pid").exists()
    shutil.copytree(root / "pg", backup / "pg")
    shutil.copytree(root / "objects", backup / "objects")

    recovery = root / "backup-recovery"
    recovery.mkdir()
    pgdata = recovery / "pg"
    restored_objects = recovery / "objects"
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    db = f"postgres://postgres@127.0.0.1:{port}/postgres?sslmode=disable"
    shutil.copytree(backup / "pg", pgdata)
    shutil.copytree(backup / "objects", restored_objects)
    stop = (args.pgbin / "pg_ctl.exe", "stop", "-D", pgdata, "-m", "fast", "-w")
    pglog = recovery / "pg.log"
    with process(pglog, args.pgbin / "postgres.exe", "-D", pgdata, "-h", "127.0.0.1", "-p", port, stop=stop) as pg:
        wait_for(pg, lambda: "ready to accept connections" in pglog.read_text(errors="replace"))
        address = recovery / "address"
        with process(recovery / "server.log", args.server, "serve", "-database-url", db,
                     "-objects-dir", restored_objects, "-listen", "127.0.0.1:0", "-address-file", address) as server:
            url = wait_for(server, lambda: address.read_text().strip() if address.exists() else None)
            for path, original in expected.items():
                assert backup_get(url, path) == original, path
            live = [row for row in snapshot["entries"] if not row["deleted"]]
            assert live
            for row in live:
                payload = backup_get(url, "/api/v1/workspaces/workspace_W/objects/" + row["sha256"], binary=True)
                assert len(payload) == row["size"] and sha256(payload).hexdigest() == row["sha256"]
    print("P3 backup restored a fixed snapshot, objects, deletion acknowledgements and approval receipts", flush=True)


def check_combined_rollback(sync, root, project, client, lease):
    bundle = root / "combined-rollback"
    restored = root / "combined-rollback-restored"
    command(sync, "sync", "--project-dir", project, "--json")

    def rollback(action, *args):
        return json.loads(command(sync, "rollback", action, "--project-dir", project, "--json", *args))

    exported = rollback("export", "--output", bundle)
    assert exported["approvals"] == 3 and exported["summaries"] == 1 and exported["tombstones"] == 1, exported
    manifest = json.loads((bundle / "manifest.json").read_text(encoding="utf-8"))
    rows = manifest["approvals"]
    assert sorted(row["decision"] for row in rows) == ["accept_once", "accept_once", "deny"]
    for row in rows:
        assert row["status"] == "executed" and row["fencing_token"] == lease["fencing_token"], row
        receipt = client.handoff_approval_decision("workspace_W", row["request_id"], row["decision_id"])
        assert receipt["thread_id"] == row["thread_id"] and receipt["reported_at"] == row["reported_at"]
    verification = rollback("verify", "--bundle", bundle)
    assert verification["ok"] and verification["summaries_checked"] == 1, verification
    applied = rollback("apply", "--bundle", bundle, "--target-dir", restored)
    assert applied["applied"] and applied["approval_history_count"] == 3, applied
    state = restored / ".lanxi-sync"
    assert {path.name for path in state.iterdir()} == {"rollback-approvals.json"}
    assert json.loads((state / "rollback-approvals.json").read_text(encoding="utf-8")) == rows
    assert (restored / "r51-entry.txt").read_bytes() == b"R51 project synchronization\n"
    summary, = manifest["summaries"]
    tombstone, = manifest["tombstones"]
    assert summary["thread_id"] == tombstone["thread_id"]
    assert summary["summary_sha256"] == tombstone["summary_sha256"]
    profile = root / "r51-rollback-profile"
    profile.mkdir()
    summary_bytes = (bundle / summary["summary_file"]).read_bytes()
    restored_summary = save_retirement_summary(
        profile, summary["thread_id"], summary_bytes.decode("utf-8"), summary["summary_sha256"],
    )
    assert restored_summary.read_bytes() == summary_bytes
    print("P3 verified a single rollback bundle with project files, conversation summary, tombstone and approvals")


def check_r51_file_entry(sync, root, url, qt=False):
    project = "fixture-owner/p2-r51"
    remote = f"https://github.com/{project}.git"
    worktrees = {key: root / f"r51-file-{key}" for key in "AB"}
    for key, path in worktrees.items():
        path.mkdir()
        command("git", "-C", path, "init", "-b", "main")
        command("git", "-C", path, "remote", "add", "origin", remote)
        command("git", "-C", path, "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                "commit", "--allow-empty", "-m", "baseline")
        command(sync, "init", "--project-dir", path, "--device-id", f"device_{key}",
                "--server-url", url, "--workspace-id", "workspace_W", "--token", f"token-{key}")
    command(sync, "lease", "acquire", "--project-dir", worktrees["A"])
    spec = {"remote": remote, "branch": "main", "memoryPath": ".codex/memories"}
    (worktrees["A"] / "r51-entry.txt").write_bytes(b"R51 project synchronization\n")
    for key, path in worktrees.items():
        profile = root / f"r51-profile-{key}"
        profile.mkdir()
        flow = PersonalSync(profile, {
            "codeOnly": True, "memory": False,
            "projects": [{**spec, "path": str(path)}],
            "rustFileSync": {"project": project, "executable": str(sync)},
        }, home=profile / "codex-home")
        dialog = None
        if qt:
            app, window, dialog = open_r51_sync_dialog(flow)
            future = dialog.future
        else:
            future = flow.request_manual_sync()
        stop = Event()
        worker = Thread(target=flow.worker, args=(stop,), daemon=True)
        worker.start()
        try:
            result = future.result(timeout=30)
            assert result and result["status"][project] == "已同步", result
            assert result["projectPaths"][project] == str(path), result
            if dialog is not None:
                dialog.refresh_result()
                assert "已同步 1 个，未同步 0 个" in dialog.body.toPlainText()
                assert project in dialog.body.toPlainText()
        finally:
            stop.set()
            worker.join(timeout=5)
            assert not worker.is_alive()
            if dialog is not None:
                dialog.close()
                window.shutdown()
                window.close()
                app.processEvents()
    assert (worktrees["B"] / "r51-entry.txt").read_bytes() == b"R51 project synchronization\n"
    print("R51 manual-sync future resolved with the original status after real Rust/PostgreSQL sync")


def check_packaged_file_entry(sync, root, executable):
    from tests.smoke_personal_exe import running, wait_for as wait_for_exe, write_json

    runtime = root / "portable-r51"
    runtime.mkdir()
    shutil.copy2(executable, runtime / executable.name)
    appdata = root / "packaged-appdata"
    source, target = (root / f"r51-file-{key}" for key in "AB")
    project = "fixture-owner/p2-r51"
    settings = {
        "codeOnly": True, "memory": False, "intervalSeconds": 2,
        "projects": [{
            "remote": f"https://github.com/{project}.git", "branch": "main",
            "memoryPath": ".codex/memories", "path": str(source),
        }],
        "rustFileSync": {"project": project},
    }
    write_json(runtime / "personal-sync.json", settings)
    write_json(runtime / "project-library.json", {"root": str(root / "desktop-projects")})
    command(sync, "lease", "acquire", "--project-dir", source)
    name, content = "bundled-engine.txt", b"Written by the bundled Rust sync engine\n"
    (source / name).write_bytes(content)
    with running(executable, runtime, local_appdata=appdata) as child:
        def synced():
            command(sync, "sync", "--project-dir", target, "--json")
            received = target / name
            return received.is_file() and received.read_bytes() == content

        wait_for_exe("打包程序通过内置 Rust 引擎同步项目", synced, child)
    migrated = appdata / "Lanxi" / "data" / "personal-sync.json"
    assert json.loads(migrated.read_text(encoding="utf-8")) == settings
    print("R51 EXE migrated its portable settings and synchronized via the bundled engine", flush=True)


def check_handoff(sync, root, url, codex=None, model_port=None):
    from handoff import find_session, install_native_inventory, session_info, sha
    from run_c0_thread_resume import PROMPT_B, native_turn

    source, target = (root / f"r51-file-{key}" for key in "AB")
    (source / "unchanged.txt").write_bytes(b"confirmed checkpoint bytes\n")
    baseline = command("git", "-C", source, "rev-parse", "HEAD").strip()
    command("git", "-C", target, "fetch", source, baseline)
    command("git", "-C", target, "reset", "--mixed", baseline)
    inventory = root / "handoff-inventory.json"
    home_a, home_b = root / "home-a", root / "home-b"
    sealed = root / "sealed"
    checkpoints = []
    if codex:
        home_b.mkdir()
        (source / "nested").mkdir()
        (source / "nested" / "fixture.txt").write_bytes(b"nested\n")
        for relative in (".", "nested"):
            original = native_turn(codex, home_a, source / relative, model_port, PROMPT_A)
            thread = original["thread"]
            path, = find_session(home_a, thread)
            data = path.read_bytes()
            thread_id, turn, cwd = session_info(data)
            assert thread_id == thread and Path(cwd) == source / relative
            destination = sealed / thread / "session.jsonl"
            destination.parent.mkdir(parents=True)
            destination.write_bytes(data)
            checkpoints.append({
                "thread_id": thread, "last_completed_turn_id": turn,
                "native_sha256": sha(data), "mapped_cwd": relative, "rollout": path.name,
            })
            (source / relative / "marker.txt").unlink()

    def write_inventory(path, rows, owner):
        path.write_text(json.dumps({"tasks": [], "ide_occupancies": [], "threads": [
            {**row, "owner_device_id": owner, "pending_approval_ids": []} for row in rows
        ]}), encoding="utf-8")

    wire_fields = ("thread_id", "last_completed_turn_id", "native_sha256", "mapped_cwd")
    write_inventory(inventory, [{key: row[key] for key in wire_fields} for row in checkpoints], "device_A")
    recovered = root / "recovered"
    recovered.mkdir()

    def handoff(project, action, *args):
        argv = (sync, "handoff", action, "--project-dir", project, "--handoff-id", "p3-wire", "--json", *args)
        if action in {"release", "acquire", "verify"}:
            lost = drop_handoff_receipt(url, project, action, argv)
            result = json.loads(command(*argv))
            receipt = result.get("receipt") or result["handoff"]
            assert receipt["operation_id"] == lost["operation_id"] and receipt["replayed"], (lost, result)
        else:
            result = json.loads(command(*argv))
        print(f"P3 {action} accepted", flush=True)
        return result

    source_lease = json.loads(command(sync, "lease", "status", "--project-dir", source, "--json"))["lease"]
    handoff(source, "begin", "--target-device-id", "device_B")
    handoff(source, "inventory", "--inventory", inventory)
    handoff(source, "checkpoint")
    handoff(source, "release")
    handoff(target, "pull")
    handoff(target, "acquire")
    record = backup_get(url, "/api/v1/workspaces/workspace_W/handoff/p3-wire")
    assert record["state"] == "TARGET_ACQUIRED" and not record["execution_allowed"], record
    assert record["fencing_token"] > source_lease["fencing_token"], (source_lease, record)
    assert_handoff_write_denied(url, "A", source_lease, 403, "lease_fenced")
    assert_handoff_write_denied(url, "B", record, 409, "target_unverified")
    handoff(target, "recover", "--target-dir", recovered)
    handoff(target, "reconcile")
    assert_handoff_write_denied(url, "B", record, 409, "target_unverified")
    target_inventory = inventory
    installed = []
    if checkpoints:
        request = Request(f"{url}/api/v1/workspaces/workspace_W/handoff/p3-wire",
                          headers={"Authorization": "Bearer token-B"})
        with urlopen(request, timeout=10) as response:
            frozen = json.load(response)["inventory"]["threads"]
        rollouts = {row["thread_id"]: row["rollout"] for row in checkpoints}
        assert {row["thread_id"] for row in frozen} == rollouts.keys()
        installed = install_native_inventory(recovered, home_b, "p3-wire", sealed, [
            {**row, "rollout": rollouts[row["thread_id"]]} for row in frozen
        ])
        target_inventory = root / "target-inventory.json"
        rows = [
            {**row, "mapped_cwd": Path(row["mapped_cwd"]).relative_to(recovered).as_posix()}
            for row in installed
        ]
        bad_inventory = root / "wrong-mapping.json"
        write_inventory(bad_inventory, [{**row, "mapped_cwd": "other"} for row in rows], "device_B")
        refused = subprocess.run(list(map(str, (
            sync, "handoff", "verify", "--project-dir", target, "--handoff-id", "p3-wire",
            "--json", "--target-dir", recovered, "--target-inventory", bad_inventory,
        ))), capture_output=True, text=True, encoding="utf-8", timeout=30)
        rejected = json.loads(refused.stdout)
        assert refused.returncode and not rejected["sent"] and not rejected["verified"], rejected
        assert all(f"thread_mapped_cwd_mismatch:{row['thread_id']}" in rejected["reasons"] for row in rows), rejected
        write_inventory(target_inventory, rows, "device_B")
    verified = handoff(target, "verify", "--target-dir", recovered, "--target-inventory", target_inventory)
    assert verified["verified"] and verified["receipt"]["execution_allowed"], verified
    assert_handoff_write_denied(url, "A", source_lease, 403, "lease_fenced")
    assert (recovered / "r51-entry.txt").read_bytes() == b"R51 project synchronization\n"
    assert (recovered / "unchanged.txt").read_bytes() == b"confirmed checkpoint bytes\n"
    for row in installed:
        thread = row["thread_id"]
        cwd = Path(row["mapped_cwd"])
        resumed = native_turn(codex, home_b, cwd, model_port, PROMPT_B, thread=thread)
        assert resumed["thread"] == thread and "B-done" in resumed["replies"]
        path, = find_session(home_b, thread)
        assert path.read_bytes().startswith((sealed / thread / "session.jsonl").read_bytes())
        assert (cwd / "marker.txt").read_text().splitlines() == ["B-marker"]
    if installed:
        print("P3 resumed both native threads in their coordinator-verified directories", flush=True)
    restored, manifest = check_handoff_file_rollback(sync, root, source)
    if checkpoints:
        rollback_home = root / "rollback-home"
        rollback_home.mkdir()
        frozen = manifest["handoff_inventory"]["threads"]
        assert {row["thread_id"] for row in frozen} == rollouts.keys()
        restored_threads = install_native_inventory(restored, rollback_home, "p3-wire", sealed, [
            {**row, "rollout": rollouts[row["thread_id"]]} for row in frozen
        ])
        for row in restored_threads:
            thread = row["thread_id"]
            cwd = Path(row["mapped_cwd"])
            path, = find_session(rollback_home, thread)
            prefix = (sealed / thread / "session.jsonl").read_bytes()
            assert path.read_bytes() == prefix
            resumed = native_turn(codex, rollback_home, cwd, model_port, PROMPT_B, thread=thread)
            assert resumed["thread"] == thread and "B-done" in resumed["replies"]
            assert path.read_bytes().startswith(prefix)
            assert (cwd / "marker.txt").read_text().splitlines() == ["B-marker"]
        print("P3 rollback restored and resumed both original native threads", flush=True)


def check_handoff_file_rollback(sync, root, source):
    bundle = root / "rollback"
    restored = root / "rollback-restored"
    (source / "r51-entry.txt").unlink()
    local = b"unpublished local bytes\n"
    (source / "local-only.txt").write_bytes(local)

    def rollback(action, *args):
        return json.loads(command(sync, "rollback", action, "--project-dir", source, "--json", *args))

    exported = rollback("export", "--handoff-id", "p3-wire", "--output", bundle)
    assert exported["exported"] and exported["baseline_kind"] == "handoff_snapshot", exported
    manifest = json.loads((bundle / "manifest.json").read_text(encoding="utf-8"))
    files = {row["path"]: row for row in manifest["files"]}
    assert files["r51-entry.txt"]["change"] == "deleted"
    assert files["local-only.txt"]["confirmation"] == "local_uncommitted"
    assert files["unchanged.txt"]["confirmation"] == "confirmed"
    assert rollback("verify", "--bundle", bundle)["ok"]
    assert rollback("apply", "--bundle", bundle, "--target-dir", restored)["applied"]
    assert not (restored / "r51-entry.txt").exists()
    assert (restored / "local-only.txt").read_bytes() == local
    assert (restored / "unchanged.txt").read_bytes() == b"confirmed checkpoint bytes\n"
    print("P3 rollback restored confirmed and local bytes while preserving the deletion", flush=True)
    return restored, manifest


def assert_handoff_write_denied(url, device, lease, status, code):
    body = {
        "operation_id": f"forbidden-write-{device}",
        "branch": "main",
        "lease": {key: lease[key] for key in ("lease_id", "fencing_token")},
        "operation": {"type": "file.deleted", "path": "r51-entry.txt", "base_version": 1},
    }
    request = Request(url + "/api/v1/workspaces/workspace_W/files/operations",
                      data=json.dumps(body).encode(), headers={
                          "Authorization": f"Bearer token-{device}", "Content-Type": "application/json",
                      })
    try:
        with urlopen(request, timeout=10) as response:
            raise AssertionError(f"handoff permitted an invalid write: HTTP {response.status}")
    except HTTPError as error:
        with error:
            failure = json.load(error)
            assert error.code == status and failure["error"]["code"] == code, failure


def drop_handoff_receipt(url, project, action, argv):
    receipts = []

    class DropReceipt(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def forward(self):
            size = int(self.headers.get("Content-Length", "0"))
            data = self.rfile.read(size) if size else None
            request = Request(url + self.path, data=data, method=self.command, headers={
                key: self.headers[key] for key in ("Authorization", "Content-Type") if key in self.headers
            })
            try:
                response = urlopen(request, timeout=10)
            except HTTPError as error:
                response = error
            with response:
                body = response.read()
                if receipts or (response.status == 200 and self.path.endswith("/handoff") and data
                                and json.loads(data).get("action") == action):
                    if not receipts:
                        receipts.append(json.loads(body))
                    self.connection.shutdown(socket.SHUT_RDWR)
                    self.close_connection = True
                    return
                self.send_response(response.status)
                self.send_header("Content-Type", response.headers.get("Content-Type", "application/json"))
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        do_GET = do_POST = forward

    config = project / ".lanxi-sync/config.json"
    prior = config.read_bytes()
    with ThreadingHTTPServer(("127.0.0.1", 0), DropReceipt) as proxy:
        thread = Thread(target=proxy.serve_forever, daemon=True)
        thread.start()
        config.write_text(json.dumps({**json.loads(prior), "server_url": f"http://127.0.0.1:{proxy.server_port}"}),
                          encoding="utf-8")
        try:
            attempt = subprocess.run(list(map(str, argv)), capture_output=True, text=True,
                                     encoding="utf-8", timeout=30)
            assert attempt.returncode and receipts, (action, attempt.stdout, attempt.stderr)
        finally:
            config.write_bytes(prior)
            proxy.shutdown()
            thread.join()
    return receipts[0]


def open_r51_sync_dialog(flow):
    from unittest.mock import patch
    from PySide6.QtWidgets import QApplication, QPushButton
    from desktop_qt import MainWindow
    import monitor

    class Shared:
        def detach(self):
            pass

    app = QApplication.instance() or QApplication([])
    with (
        patch.object(monitor, "ROOT", flow.root),
        patch.object(monitor, "personal_sync", flow),
        patch.object(monitor, "start_background_service", side_effect=lambda stop: (stop, None)),
        patch("desktop_glass.local_wallpapers", return_value=[]),
    ):
        window = MainWindow(Shared())
        window.show()
        window.timer.stop()
        window.approval_timer.stop()
        window.activity_timer.stop()
        button = next(button for button in window.edge_menu.panel.findChildren(QPushButton)
                      if button.text() == "合流")
        button.click()
    dialog = window.manual_sync_dialog
    assert dialog.windowTitle() == "合流 · 手动同步"
    assert "等待后台开始" in dialog.body.toPlainText()
    return app, window, dialog


def check_clients(sync, root, url, model_port, qt=False):
    native_roots = {key: root / f"lanxi-p2-device-{key}" for key in "AB"}
    homes = {key: path / "codex-home" for key, path in native_roots.items()}
    for home in homes.values():
        write_codex_config(home, model_port)
    rpc = UniversalRPC("codex", custom_process=UniversalRPC._find_process(
        "codex", env=dict(os.environ, CODEX_HOME=str(homes["A"]), NO_PROXY="localhost,127.0.0.1"),
    ))
    try:
        source = rpc.call("thread/start", {
            "cwd": str(root), "approvalPolicy": "never", "sandbox": "workspace-write",
        })["thread"]["id"]
        assert dispatch_message(rpc, source, "m1", PROMPT_A)["state"] == "confirmed"
        wait_for_idle(rpc, source)
        target = rpc.call("thread/start", {
            "cwd": str(root), "approvalPolicy": "never", "sandbox": "workspace-write",
        })["thread"]["id"]
        summary = prepare_retirement_summary(root, source, target, "# Session summary")
        rpc.call("thread/inject_items", {"threadId": target, "items": [summary["native_item"]]})
    finally:
        rpc.close()
        rpc.p.wait(timeout=5)
    source_path, _, _ = local_version(homes["A"], source)
    copy = homes["B"] / source_path.relative_to(homes["A"])
    copy.parent.mkdir(parents=True)
    shutil.copyfile(source_path, copy)

    for key in "AB":
        (root / key).mkdir()
        command(sync, "init", "--project-dir", root / key, "--device-id", f"device_{key}",
                "--server-url", url, "--workspace-id", "workspace_W", "--token", f"token-{key}")

    def bridge_env(key):
        return dict(os.environ, LANXI_P2_FIXTURE_ROOT=str(native_roots[key]),
                    LANXI_NATIVE_BRIDGE=sys.executable,
                    LANXI_NATIVE_BRIDGE_SCRIPT=str(Path(__file__).with_name("p2_native_bridge.py")))

    def cli(key, *args):
        return json.loads(subprocess.check_output(
            [str(sync), "conversation", *map(str, args), "--project-dir", str(root / key), "--json"],
            encoding="utf-8", env=bridge_env(key), timeout=45,
        ))

    send = cli("A", "send", "--thread-id", source, "--item-id", "m1", "--content", PROMPT_A)["send"]
    assert send["mirror_status"] == "confirmed" and send["mirror_seq"] == 1, send
    pull = cli("B", "sync")["report"]
    assert pull["events_applied"] == 1, pull
    assert cli("B", "sync")["report"]["events_applied"] == 0
    check_pilot_send(sync, root, bridge_env("A"), source)
    pull = cli("B", "sync")["report"]
    assert pull["events_applied"] == 1, pull

    offline_item = "native-offline-m3"
    with socket.socket() as offline:
        offline.bind(("127.0.0.1", 0))
        offline_url = f"http://127.0.0.1:{offline.getsockname()[1]}"
        sent = cli("A", "send", "--thread-id", source, "--item-id", offline_item,
                   "--content", PROMPT_A, "--server-url", offline_url)["send"]
    assert sent["persisted"] and sent["adapter_called"] and sent["status"] == "confirmed", sent
    assert sent["mirror_status"] == "pending" and sent["mirror_seq"] is None, sent
    assert cli("B", "sync")["report"]["events_applied"] == 0
    resumed = cli("A", "sync")["report"]
    assert resumed["mirror_confirmed"] == 1, resumed
    assert cli("A", "sync")["report"]["mirror_confirmed"] == 0
    assert cli("B", "sync")["report"]["events_applied"] == 1
    history = cli("B", "messages", "--thread-id", source)["messages"]
    assert sum(row["item_id"] == offline_item for row in history) == 1

    event = verified_summary_event(homes["A"], "workspace_W", source, target, "s1", summary)
    def api(path, payload=None, expected=200):
        body = None if payload is None else json.dumps(payload).encode("utf-8")
        request = Request(f"{url}/api/v1/conversations{path}", body,
                          {"Authorization": "Bearer token-A", "Content-Type": "application/json"})
        try:
            response = urlopen(request, timeout=10)
        except HTTPError as error:
            response = error
        with response:
            assert response.status == expected, (path, response.status, response.read())
            return json.load(response)

    assert api("/events", event)["event"]["item_id"] == "s1"
    removed = cli("A", "delete", "--thread-id", source, "--deletion-id", "d1",
                  "--summary-file", summary["path"], "--target-thread-id", target,
                  "--target-item-id", "s1", "--sync")["deletion"]
    assert removed["acked"], removed
    assert local_version(homes["A"], source) is None
    assert local_version(homes["B"], source) is not None
    progress_path = f"/{source}/deletions/d1?workspace_id=workspace_W"
    progress = api(progress_path)
    assert progress["pending_device_ids"] == ["device_B"], progress
    assert {ack["device_id"] for ack in progress["acks"]} == {"device_A"}, progress
    recovered = cli("B", "sync")["report"]
    assert recovered["tombstones_applied"] == recovered["tombstones_acked"] == 1, recovered
    assert cli("B", "messages", "--thread-id", source)["messages"] == []
    assert local_version(homes["B"], source) is None
    assert cli("B", "sync")["report"]["tombstones_acked"] == 0
    complete = api(progress_path)
    assert {ack["device_id"] for ack in complete["acks"]} == {"device_A", "device_B"}, complete
    assert not complete["pending_device_ids"]
    deletion = {
        "workspace_id": "workspace_W", "deletion_id": "d1",
        "summary_sha256": summary["summary_sha256"], "target_thread_id": target,
        "target_item_id": "s1",
    }
    repeated = api(f"/{source}/deletions", deletion)
    assert repeated["replayed"] and repeated["deletion"] == complete["deletion"]
    api(f"/{source}/deletions", {**deletion, "summary_sha256": "0" * 64}, expected=409)
    api("/events", {**event, "thread_id": source, "source_event_id": "late"}, expected=410)
    assert api(progress_path) == complete
    check_native_desktop_outbox(sync, root, model_port, qt=qt)
    print("P2 real PostgreSQL coordinator passed replay, offline deletion and cleanup receipts")


def check_native_desktop_outbox(sync, root, model_port, qt=False):
    from unittest.mock import patch
    from handoff import find_session
    from conversation_pipe import run_mirror
    import monitor

    directory = root / "native-desktop-outbox"
    directory.mkdir()
    home = directory / "codex-home"
    write_codex_config(home, model_port)
    env = dict(os.environ, CODEX_HOME=str(home), NO_PROXY="localhost,127.0.0.1")
    rpc = UniversalRPC("codex", custom_process=UniversalRPC._find_process("codex", env=env))
    controller = monitor.LocalTaskControl(directory / "task-control.sqlite3", "codex")
    try:
        thread = rpc.call("thread/start", {
            "cwd": str(directory), "approvalPolicy": "never", "sandbox": "workspace-write",
        })["thread"]["id"]
        settings = {"conversationSync": {"projectDir": str(root / "A"), "threads": [thread], "executable": str(sync)}}
        prior_turn_ids = []
        if qt:
            seed = dispatch_message(rpc, thread, "existing-r51-session", PROMPT_A)
            assert seed["state"] == "confirmed", seed
            wait_for(rpc.p, lambda: any(b'"type":"task_complete"' in path.read_bytes()
                                      for path in find_session(home, thread)))
            wait_for_idle(rpc, thread, seed["turn_id"])
            prior_turn_ids.append(seed["turn_id"])
        config_path = root / "A/.lanxi-sync/config.json"
        original = config_path.read_bytes()
        with socket.socket() as offline:
            offline.bind(("127.0.0.1", 0))
            url = f"http://127.0.0.1:{offline.getsockname()[1]}"
            config_path.write_text(json.dumps({**json.loads(original), "server_url": url}), encoding="utf-8")
            try:
                with patch.object(monitor, "config", return_value=settings):
                    if qt:
                        operation, turn = click_native_desktop_send(directory, controller, rpc, thread)
                        first = {"turn": {"id": turn}}
                    else:
                        operation = "r51-native-outbox"
                        first = controller._send_message(rpc, thread, operation, PROMPT_A, active_turn=None, guard=lambda: True)
                    wait_for(rpc.p, lambda: any(b'"type":"task_complete"' in path.read_bytes()
                                              for path in find_session(home, thread)))
                    wait_for_idle(rpc, thread, first["turn"]["id"])
                    replay = controller._send_message(rpc, thread, operation, PROMPT_A, active_turn=None, guard=lambda: True)
            finally:
                config_path.write_bytes(original)
        assert first == replay and first["turn"]["id"]
        saved = rpc.call("thread/read", {"threadId": thread, "includeTurns": True})["thread"]
        assert [turn["id"] for turn in saved["turns"]] == [*prior_turn_ids, first["turn"]["id"]]
        messages = json.loads(command(sync, "conversation", "messages", "--thread-id", thread,
                                      "--project-dir", root / "A", "--json"))["messages"]
        assert sum(row["item_id"] == operation for row in messages) == 1, messages
        server_url = json.loads(original)["server_url"]
        endpoint = f"/api/v1/conversations/{thread}/events?workspace_id=workspace_W&after_seq=0"
        try:
            initial = backup_get(server_url, endpoint)["events"]
        except HTTPError as error:
            assert error.code == 404
            initial = []
        assert not initial, initial
        stop = Event()
        mirror = Thread(target=run_mirror, args=(stop, lambda: settings["conversationSync"]), daemon=True)
        mirror.start()
        try:
            def delivered():
                try:
                    return backup_get(server_url, endpoint)["events"]
                except HTTPError as error:
                    if error.code != 404:
                        raise
                    return None
            events = wait_for(rpc.p, delivered)
            assert [event["item_id"] for event in events] == [operation], events
            assert events[0]["turn_id"] == first["turn"]["id"], events
        finally:
            stop.set()
            mirror.join(8)
            assert not mirror.is_alive()
        command(sync, "conversation", "sync", "--project-dir", root / "B", "--json")
        with patch.object(monitor, "ROOT", directory), patch.dict(os.environ, {"CODEX_HOME": str(home)}):
            with patch.object(monitor, "config", return_value=settings):
                sender = monitor.conversation_for(thread)["messages"]
            receiver_settings = {"conversationSync": {**settings["conversationSync"], "projectDir": str(root / "B")}}
            with patch.object(monitor, "config", return_value=receiver_settings), patch.dict(os.environ, {"CODEX_HOME": str(root / "receiver-home")}):
                receiver = monitor.conversation_for(thread)["messages"]
                if qt:
                    check_readonly_mirrored_qt(root, thread, receiver_settings)
        expected_count = len(prior_turn_ids) + 1
        assert sum(row["role"] == "user" and row["text"] == PROMPT_A for row in sender) == expected_count
        assert [(row["id"], row["text"]) for row in receiver] == [(operation, PROMPT_A)]
    finally:
        rpc.close()
        rpc.p.wait(timeout=5)
        controller.db.close()
    print("R51 task controller dispatched once and the mirror worker uploaded the event after coordinator reconnect", flush=True)


def check_readonly_mirrored_qt(root, thread, settings):
    from unittest.mock import patch
    from PySide6.QtTest import QTest
    from desktop_qt import MainWindow
    from conversation_pipe import run_mirror
    import monitor

    class Shared:
        def detach(self):
            pass

    profile = root / "receiver-qt-profile"
    profile.mkdir()
    isolated_state = {**monitor.snapshot(), "threads": [], "controls": {"tasks": [], "operations": []}}
    with (
        patch.object(monitor, "ROOT", profile),
        patch.object(monitor, "controller", None),
        patch.object(monitor, "state", isolated_state),
        patch.object(monitor, "start_background_service", side_effect=lambda stop: (stop, None)),
        patch("desktop_glass.local_wallpapers", return_value=[]),
    ):
        stop = Event()
        def report(rows):
            monitor.update(conversationMirrorThreads=rows)
            stop.set()
        mirror = Thread(target=run_mirror, args=(stop, lambda: settings["conversationSync"], report), daemon=True)
        mirror.start()
        mirror.join(8)
        stop.set()
        assert [row["id"] for row in monitor.snapshot()["threads"]] == [thread]
        with patch.object(monitor, "_workspace_online", False):
            assert monitor.snapshot()["threads"] == []
        window = MainWindow(Shared())
        try:
            window.show()
            window.timer.stop()
            window.approval_timer.stop()
            window.activity_timer.stop()
            window.change_task("codex", thread)
            window.refresh()
            assert thread in window.task_items
            deadline = time.monotonic() + 10
            while PROMPT_A not in window.conversation.toPlainText() and time.monotonic() < deadline:
                QTest.qWait(20)
            assert window.conversation.toPlainText().count(PROMPT_A) == 1
            assert not window.send_button.isEnabled()
            print("R51 receiver rendered one synchronized message while keeping send disabled", flush=True)
        finally:
            window.shutdown()
            window.close()


def click_native_desktop_send(directory, controller, rpc, thread):
    from unittest.mock import patch
    from PySide6.QtCore import Qt
    from PySide6.QtTest import QTest
    from PySide6.QtWidgets import QApplication
    from desktop_qt import MainWindow
    from rpc_errors import RPCNotSent
    import monitor

    class Shared:
        def detach(self):
            pass

    controller.seed([thread], managed=False)
    controller.runtime[thread] = {
        "threadId": thread, "title": "P2 real outbox", "cwd": str(directory),
        "canControl": True, "status": "connected", "threadStatus": {"type": "idle"},
    }
    rpc.owned_threads = {thread}
    app = QApplication.instance() or QApplication([])
    snapshot = monitor.snapshot
    with (
        patch.object(monitor, "ROOT", directory),
        patch.object(monitor, "controller", controller),
        patch.object(monitor, "snapshot", side_effect=lambda: {**snapshot(), "controls": controller.snapshot()}),
        patch.object(monitor, "start_background_service", side_effect=lambda stop: (stop, None)),
        patch("desktop_glass.local_wallpapers", return_value=[]),
    ):
        window = MainWindow(Shared())
        try:
            window.show()
            window.timer.stop()
            window.approval_timer.stop()
            window.activity_timer.stop()
            window.change_task("codex", thread)
            window.refresh()
            window.message_edit.setPlainText(PROMPT_A)
            assert window.send_button.isEnabled()
            QTest.mouseClick(window.send_button, Qt.MouseButton.LeftButton)
            assert "待发送" in window.conversation.toPlainText() and not window.message_edit.toPlainText()
            queued = wait_for(rpc.p, lambda: controller.snapshot()["operations"])
            operation = queued[0]["id"]
            with patch("conversation_pipe.send_user_message", side_effect=RPCNotSent("connection closed before write")):
                controller._drain(rpc)
            waiting = controller.snapshot()["operations"][0]
            assert waiting["status"] == "queued" and "重连" in waiting["message"], waiting
            app.processEvents()
            window.refresh()
            assert "等待重连" in window.conversation.toPlainText()
            controller._drain(rpc)
            settled = controller.snapshot()["operations"][0]
            assert settled["status"] == "succeeded" and settled["messageTurnId"], settled
            window.refresh()
            assert "已送达" in window.conversation.toPlainText()
            print("R51 Qt send retained its pending bubble across a pre-write disconnect", flush=True)
            return operation, settled["messageTurnId"]
        finally:
            window.shutdown()
            window.close()
            app.processEvents()


def check_pilot_send(sync, root, env, thread_id):
    desktop = Path(__file__).resolve().parents[2] / "desktop"
    env.update(LANXI_P2_SYNC_EXE=str(sync), LANXI_P2_PROJECT=str(root / "A"))
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    origin = f"http://127.0.0.1:{port}"
    local = f"{origin}/local/conversations"

    def read_status():
        try:
            with urlopen(f"{local}/status", timeout=2) as response:
                return json.load(response)
        except (OSError, ValueError):
            return None

    with process(root / "vite.log", "node", desktop / "node_modules/vite/bin/vite.js",
                 "--port", port, "--strictPort", cwd=desktop, env=env) as vite:
        assert wait_for(vite, read_status)["device_id"] == "device_A"
        data = json.dumps({"threadId": thread_id, "itemId": "desktop-m2",
                           "content": PROMPT_A}).encode("utf-8")
        request = Request(f"{local}/send", data, {
            "Content-Type": "application/json", "Origin": origin,
        })
        with urlopen(request, timeout=65) as response:
            sent = json.load(response)["send"]
        assert sent["persisted"] and sent["adapter_called"] and sent["status"] == "confirmed", sent
        assert sent["mirror_status"] == "confirmed" and sent["mirror_seq"] == 2, sent
        with urlopen(request, timeout=20) as response:
            replay = json.load(response)["send"]
        assert replay["persisted"] and not replay["adapter_called"] and replay["mirror_seq"] == 2, replay
    print("P2 local desktop HTTP send persisted, reached Codex and replayed without a second send")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("pgbin", "server", "sync", "work"):
        parser.add_argument(f"--{name}", type=lambda path: Path(path).resolve(), required=True)
    parser.add_argument("--qt", action="store_true", help="also exercise the original Qt sync dialog")
    parser.add_argument("--p3-approvals", action="store_true", help="also exercise coordinator-backed native approvals")
    parser.add_argument("--p3-handoff", action="store_true", help="exercise the real CLI handoff after file sync")
    parser.add_argument("--codex", type=lambda path: Path(path).resolve(), help="add two native threads to the P3 handoff")
    parser.add_argument("--exe", type=lambda path: Path(path).resolve(), help="exercise bundled sync in the Windows EXE")
    parser.add_argument("--p3-backup", action="store_true", help="restore a stopped PostgreSQL fixture into empty data directories")
    parser.add_argument("--https-cert", type=Path, help="PEM certificate chain for localhost, trusted by Windows")
    parser.add_argument("--https-key", type=Path, help="PEM private key for the localhost fixture")
    args = parser.parse_args()
    if bool(args.https_cert) != bool(args.https_key) or (args.https_cert and not args.exe):
        parser.error("--https-cert and --https-key must be supplied together with --exe")
    if args.p3_backup and (not args.qt or not args.p3_approvals or args.p3_handoff or args.exe):
        parser.error("--p3-backup requires --qt and --p3-approvals")
    run(args)
