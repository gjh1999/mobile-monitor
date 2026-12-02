"""C0：用 R51 封存/恢复工具验证原 Codex 线程跨目录接续。

设备 A（identity=office）在项目 A 的专用线程执行一轮，通过原生
Codex CLI 的 exec_command 在 marker.txt 追加一行 A；退出 CLI 后按
``handoff.capture`` 封存。设备 B（identity=laptop）使用不同的
CODEX_HOME 和不同的绝对目录，从 seed 恢复后由 ``handoff.prepare_resume``
装入原线程，再用 ``codex exec resume <原线程 ID>`` 在 B 的映射目录执行
一轮并追加一行 B。

本用例断言：
1. B 的新轮次使用与 A 相同的线程 ID；
2. B 的历史仍包含 A 的已完成轮次，且恢复后的历史与封存记录逐字节一致；
3. B 的新轮次实际在 B 的目标目录执行（最后一轮 turn_context.cwd）；
4. marker 最终只有一行 A 和一行 B，A 的工具调用没有被重放。

模型后端使用仅监听回环的本地 Responses 夹具，不连接真实模型服务。
真实已登录 Codex 模型与第二台物理设备留待负责人复验，结果中明确标记。
"""

import argparse
import hashlib
import json
import os
import platform
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve()
REPO_ROOT = HERE.parents[3]
sys.path.insert(0, str(REPO_ROOT))

from handoff import capture, find_session, prepare_resume, restore, session_info, verify_installed_checkpoint  # noqa: E402

PROJECT = 'c0-thread-resume'
TURN_A_TOKEN = 'C0-TURN-A'
TURN_B_TOKEN = 'C0-TURN-B'
PROMPT_A = (f'{TURN_A_TOKEN} fixture: run exec_command to append the line '
            '"A-marker" to marker.txt, then report A-done.')
PROMPT_B = (f'{TURN_B_TOKEN} fixture: continue this original thread and run '
            'exec_command to append the line "B-marker" to marker.txt, then report B-done.')

REAL_PROMPT_A = (
    'Use the shell tool to run exactly this PowerShell command in the current working directory: '
    "Add-Content -LiteralPath 'marker.txt' -Value 'A-marker'; "
    "Write-Output ('CWD=' + (Get-Location).Path). Then reply with A-done.")
REAL_PROMPT_B = (
    'This is the original resumed thread. Use the shell tool to run exactly this PowerShell command '
    "in the current working directory: Add-Content -LiteralPath 'marker.txt' -Value 'B-marker'; "
    "Write-Output ('CWD=' + (Get-Location).Path). Then reply with B-done.")


class FixtureState:
    """Shared state for the local Responses API fixture."""

    def __init__(self):
        self.requests = []
        self.full_requests = []
        self.lock = threading.Lock()


STATE = FixtureState()


def _user_text(body):
    texts = []
    for item in body.get('input', []):
        if item.get('type') != 'message' or item.get('role') != 'user':
            continue
        for part in item.get('content', []):
            if part.get('type') == 'input_text':
                texts.append(part.get('text', ''))
    return '\n'.join(texts)


def _label(body):
    blob = _user_text(body)
    return 'B' if TURN_B_TOKEN in blob else 'A'


def _has_tool_output(body):
    """True only when the *current* model request ends with a tool result.

    A resumed turn also carries old function_call_output items in its history,
    so merely seeing one anywhere is not enough: check the last input item.
    """
    items = [item for item in body.get('input', []) if isinstance(item, dict)]
    return bool(items) and items[-1].get('type') == 'function_call_output'


class FixtureHandler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        if not self.path.endswith('/responses'):
            self.send_error(404)
            return
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        label = _label(body)
        followup = _has_tool_output(body)
        blob = _user_text(body)
        with STATE.lock:
            STATE.requests.append(dict(
                index=len(STATE.requests) + 1,
                label=label,
                followup=followup,
                prior_turn_a_token=TURN_A_TOKEN in blob,
                prior_turn_b_token=TURN_B_TOKEN in blob,
                function_call_outputs=sum(
                    1 for item in body.get('input', [])
                    if isinstance(item, dict) and item.get('type') == 'function_call_output'),
            ))
            STATE.full_requests.append(body)
        if followup:
            text = f'{label}-done'
            item = dict(type='message', id=f'msg_{label}', status='completed', role='assistant',
                        content=[dict(type='output_text', text=text, annotations=[])])
            response = dict(id=f'resp_{label}_done', object='response', status='completed', output=[item],
                            usage=dict(input_tokens=1, output_tokens=1, total_tokens=2))
            events = [
                ('response.created', dict(response=dict(id=response['id'], status='in_progress'))),
                ('response.output_item.added',
                 dict(output_index=0, item=dict(item, content=[]))),
                ('response.output_text.delta',
                 dict(item_id=item['id'], output_index=0, content_index=0, delta=text)),
                ('response.output_item.done', dict(output_index=0, item=item)),
                ('response.completed', dict(response=response)),
            ]
        else:
            # Relative path only: the command must append in the tool's real
            # working directory, not in a path supplied by the fixture. The
            # command also reports that directory so the session log carries
            # independent evidence of where it actually ran.
            command = (f"Add-Content -LiteralPath 'marker.txt' -Value '{label}-marker'; "
                       "Write-Output ('CWD=' + (Get-Location).Path)")
            arguments = json.dumps({'cmd': command})
            call = dict(type='function_call', id=f'fc_{label}', call_id=f'call_{label}',
                        name='exec_command', arguments=arguments, status='completed')
            response = dict(id=f'resp_{label}_call', object='response', status='completed', output=[call],
                            usage=dict(input_tokens=1, output_tokens=1, total_tokens=2))
            events = [
                ('response.created', dict(response=dict(id=response['id'], status='in_progress'))),
                ('response.output_item.added',
                 dict(output_index=0, item=dict(call, arguments='', status='in_progress'))),
                ('response.function_call_arguments.delta',
                 dict(item_id=call['id'], output_index=0, delta=arguments)),
                ('response.function_call_arguments.done',
                 dict(item_id=call['id'], output_index=0, arguments=arguments)),
                ('response.output_item.done', dict(output_index=0, item=call)),
                ('response.completed', dict(response=response)),
            ]
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        for event, fields in events:
            self.wfile.write(f'event: {event}\ndata: {json.dumps(dict(type=event, **fields))}\n\n'.encode())


def run_git(repo, *args, check=True):
    proc = subprocess.run(['git', '-C', str(repo), *map(str, args)],
                          capture_output=True, text=True, encoding='utf-8', errors='replace')
    if check and proc.returncode:
        raise RuntimeError(f'git {" ".join(map(str, args))} failed: {proc.stderr.strip()}')
    return proc


def write_codex_config(home, port, real_login=False, model='gpt-6.2-astra'):
    home.mkdir(parents=True, exist_ok=True)
    if real_login:
        (home / 'config.toml').write_text(f'model = "{model}"\n', encoding='utf-8')
        return
    (home / 'config.toml').write_text(f'''model = "gpt-5.4"
model_provider = "lanxi_c0_fixture"
[model_providers.lanxi_c0_fixture]
name = "Lanxi C0 local fixture"
base_url = "http://127.0.0.1:{port}/v1"
wire_api = "responses"
stream_max_retries = 0
request_max_retries = 0
''', encoding='utf-8')


def native_turn(exe, home, cwd, port, prompt, thread=None, timeout=120,
                real_login=False, model='gpt-6.2-astra'):
    """Run one native `codex exec` turn (optionally resuming an existing thread)."""
    write_codex_config(home, port, real_login=real_login, model=model)
    env = dict(os.environ, CODEX_HOME=str(home))
    if not real_login:
        env['NO_PROXY'] = 'localhost,127.0.0.1'
    args = [exe, 'exec', '--json', '--skip-git-repo-check', '-s', 'danger-full-access',
            '-c', 'approval_policy="never"', '--cd', str(cwd)]
    args += ['resume', thread, prompt] if thread else [prompt]
    started = time.monotonic()
    proc = subprocess.run(args, env=env, stdin=subprocess.DEVNULL, capture_output=True,
                          text=True, encoding='utf-8', errors='replace', timeout=timeout)
    elapsed = round(time.monotonic() - started, 3)
    events = []
    for line in proc.stdout.splitlines():
        if line.startswith('{'):
            try:
                events.append(json.loads(line))
            except json.JSONDecodeError:
                pass
    thread_id = next((e.get('thread_id') for e in events if e.get('type') == 'thread.started'), None)
    completed = any(e.get('type') == 'turn.completed' for e in events)
    replies = [e['item'].get('text') for e in events
               if e.get('type') == 'item.completed' and e.get('item', {}).get('type') == 'agent_message']
    if proc.returncode != 0 or thread_id is None or not completed:
        raise RuntimeError(f'native CLI failed (exit {proc.returncode}, thread {thread_id}, '
                           f'completed {completed}): {proc.stderr[-2000:]} {proc.stdout[-2000:]}')
    return dict(thread=thread_id, elapsed=elapsed, replies=replies, events=events,
                stdout=proc.stdout, stderr=proc.stderr, argv=args)


def _output_text(output):
    """Flatten the two output shapes used by the fixture and the real CLI.

    Real CLI output can be a list of text parts whose second part is a JSON
    string containing the command's ``output``. Replace that JSON part with
    its decoded ``output`` so the CWD line is not matched in escaped form.
    """
    blocks = []
    if isinstance(output, str):
        blocks.append(output)
    elif isinstance(output, list):
        blocks.extend(part.get('text', '') for part in output if isinstance(part, dict))
    normalized = []
    for block in blocks:
        try:
            value = json.loads(block)
        except (json.JSONDecodeError, TypeError):
            normalized.append(block)
            continue
        if isinstance(value, dict) and isinstance(value.get('output'), str):
            normalized.append(value['output'])
        else:
            normalized.append(block)
    return '\n'.join(normalized)


def _command_from_custom_tool(tool_input):
    """Extract cmd:"..." from the JavaScript input used by the real Codex CLI."""
    match = re.search(r'cmd\s*:\s*"((?:[^"\\]|\\.)*)"', tool_input or '')
    if not match:
        return ''
    try:
        return json.loads('"' + match.group(1) + '"')
    except json.JSONDecodeError:
        return match.group(1)


def tool_executions(data):
    """Parse shell calls and the CWD= line printed by each command.

    The loopback fixture records ``function_call`` items named ``exec_command``.
    The real ChatGPT Codex CLI records ``custom_tool_call`` items named ``exec``
    whose JavaScript input wraps ``tools.exec_command({cmd: ...})``.
    """
    calls = {}
    for line in data.splitlines():
        try:
            event = json.loads(line)
        except (json.JSONDecodeError, UnicodeDecodeError):
            continue
        payload = event.get('payload', {})
        if event.get('type') != 'response_item':
            continue
        kind = payload.get('type')
        if kind == 'function_call' and payload.get('name') == 'exec_command':
            call_id = payload.get('call_id')
            try:
                arguments = json.loads(payload.get('arguments') or '{}')
            except (json.JSONDecodeError, TypeError):
                arguments = {}
            calls[call_id] = dict(call_id=call_id, command=arguments.get('cmd', ''),
                                  output=None, cwd=None)
        elif kind == 'custom_tool_call' and payload.get('name') == 'exec':
            call_id = payload.get('call_id')
            calls[call_id] = dict(call_id=call_id, command=_command_from_custom_tool(payload.get('input')),
                                  output=None, cwd=None)
        elif kind in ('function_call_output', 'custom_tool_call_output'):
            call_id = payload.get('call_id')
            if call_id in calls:
                text = _output_text(payload.get('output'))
                calls[call_id]['output'] = text
                match = re.search(r'CWD=([^\r\n]+)', text)
                if match and match.group(1).strip():
                    calls[call_id]['cwd'] = match.group(1).strip()
    return list(calls.values())


def sanitized_request(body):
    """Drop fixture-local installation/cache identifiers from the evidence copy."""
    copy = dict(body)
    copy.pop('client_metadata', None)
    copy.pop('prompt_cache_key', None)
    return copy


def sha_file(path):
    digest = hashlib.sha256()
    with Path(path).open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def marker_lines(path):
    return [line for line in Path(path).read_text(encoding='utf-8').splitlines() if line]


def install_credentials(auth, homes, copies):
    """Copy the login file into isolated homes and register copies for cleanup.

    A target is registered before writing, so a partially written or failed
    copy is still removed. Existing targets are refused: only copies created
    by this run may be removed, and the source file is never touched.
    """
    for home in homes:
        home.mkdir(parents=True, exist_ok=True)
        target = home / 'auth.json'
        if target.exists():
            raise RuntimeError(f'隔离 CODEX_HOME 已有凭据，拒绝覆盖: {target}')
        copies.append(target)
        shutil.copy2(auth, target)


def remove_credentials(copies):
    """Remove only the auth.json copies created by this run."""
    for target in copies:
        try:
            target.unlink()
        except FileNotFoundError:
            pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--work', type=Path, help='用于 A/B 项目、seed、交接包和两个 CODEX_HOME 的隔离目录')
    parser.add_argument('--evidence', type=Path, help='证据输出目录（必须尚不存在）')
    parser.add_argument('--codex', help='codex 可执行文件路径；默认从 PATH 查找')
    parser.add_argument('--real-login', action='store_true',
                        help='使用本机 ChatGPT 登录的隔离副本连接真实模型（默认使用回环夹具）')
    parser.add_argument('--model', default='gpt-6.2-astra', help='--real-login 时使用的模型名')
    parser.add_argument('--auth', type=Path,
                        help='--real-login 时复制的 auth.json；默认为 %%USERPROFILE%%/.codex/auth.json')
    parser.add_argument('--timeout', type=int, help='单轮超时秒数（默认夹具 120，真实登录 300）')
    args = parser.parse_args()

    run_id = datetime.now(timezone.utc).strftime('%Y%m%dT%H%M%SZ') + '-' + secrets.token_hex(3)
    work = args.work or Path(tempfile.mkdtemp(prefix='lanxi-c0-'))
    work = work.absolute()
    if work.exists() and any(work.iterdir()):
        parser.error(f'--work 目录必须为空或尚不存在: {work}')
    work.mkdir(parents=True, exist_ok=True)
    evidence = (args.evidence or HERE.parent / 'evidence' / run_id).absolute()
    if evidence.exists():
        parser.error(f'--evidence 目录已存在: {evidence}')

    exe = args.codex or shutil.which('codex.exe') or shutil.which('codex')
    if not exe:
        parser.error('找不到 codex 可执行文件，请用 --codex 指定')
    codex_version = subprocess.check_output([exe, '--version'], text=True, encoding='utf-8').strip()

    source = work / 'device-a' / 'project-a'
    dest_parent = work / 'device-b'
    dest = dest_parent / 'project-b'
    home_a = work / 'device-a' / 'codex-home'
    home_b = work / 'device-b' / 'codex-home'
    seed = work / 'seed'
    packages = work / 'packages'
    packages.mkdir(parents=True)
    dest_parent.mkdir(parents=True)

    auth_copies = []
    try:
        if args.real_login:
            auth = (args.auth or Path(os.environ.get('USERPROFILE', '')) / '.codex' / 'auth.json').absolute()
            if not auth.is_file():
                parser.error(f'缺少本机登录凭据: {auth}')
            # 同一 ChatGPT 账户，两个隔离 CODEX_HOME；原始 auth.json 不修改。
            install_credentials(auth, (home_a, home_b), auth_copies)

        # 设备 A：共享基线提交 + 一个未推送提交。
        source.mkdir(parents=True)
        run_git(source, 'init', '--quiet', '-b', 'main')
        run_git(source, 'config', 'user.name', 'C0 Fixture')
        run_git(source, 'config', 'user.email', 'c0-fixture@example.invalid')
        (source / 'marker.txt').write_bytes(b'')
        (source / 'README.md').write_text('C0 thread-resume fixture\n', encoding='utf-8')
        run_git(source, 'add', '.')
        run_git(source, 'commit', '-qm', 'shared base')
        base = run_git(source, 'rev-parse', 'HEAD').stdout.strip()
        run_git(work, 'clone', '--quiet', '--no-local', str(source), str(seed))
        (source / 'notes-a.txt').write_text('device A unpushed commit\n', encoding='utf-8')
        run_git(source, 'add', 'notes-a.txt')
        run_git(source, 'commit', '-qm', 'A unpushed commit')
        head_a = run_git(source, 'rev-parse', 'HEAD').stdout.strip()

        server = None
        thread = None
        port = None
        if not args.real_login:
            server = ThreadingHTTPServer(('127.0.0.1', 0), FixtureHandler)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            port = server.server_address[1]
        timeout = args.timeout or (300 if args.real_login else 120)
        prompt_a = REAL_PROMPT_A if args.real_login else PROMPT_A
        prompt_b = REAL_PROMPT_B if args.real_login else PROMPT_B
        result = {}
        try:
            # A 轮：真实原生 CLI 在项目 A 追加 A。
            native_a = native_turn(exe, home_a, source, port, prompt_a, timeout=timeout,
                                   real_login=args.real_login, model=args.model)
            session_a_file, = find_session(home_a, native_a['thread'])
            session_a = session_a_file.read_bytes()
            sid_a, turn_a, cwd_a = session_info(session_a)
            assert sid_a == native_a['thread'], (sid_a, native_a['thread'])
            a_after_a_lines = marker_lines(source / 'marker.txt')
            assert a_after_a_lines == ['A-marker']
            a_marker_after_a_bytes = (source / 'marker.txt').read_bytes()
            a_marker_after_a = sha_file(source / 'marker.txt')
            assert 'A-done' in native_a['replies'], native_a['replies']
            executions_a = tool_executions(session_a)
            assert len(executions_a) == 1, executions_a
            a_exec = executions_a[0]
            assert 'A-marker' in a_exec['command'], a_exec
            assert a_exec['cwd'] and Path(a_exec['cwd']).resolve() == source.resolve(), a_exec

            # 退出 A 端 CLI（native_turn 已结束）后封存并恢复。
            package = packages / 'a-to-b.zip'
            capture_receipt = capture(source, home_a, PROJECT, base, sid_a, [], package)
            assert capture_receipt['turn'] == turn_a, (capture_receipt, turn_a)
            restore_receipt = restore(package, capture_receipt['sha256'], PROJECT, seed, dest)
            assert restore_receipt['thread'] == sid_a and restore_receipt['turn'] == turn_a
            assert run_git(dest, 'rev-parse', 'HEAD').stdout.strip() == head_a
            assert marker_lines(dest / 'marker.txt') == ['A-marker']
            b_marker_before_sha = sha_file(dest / 'marker.txt')
            assert b_marker_before_sha == a_marker_after_a, (b_marker_before_sha, a_marker_after_a)
            source_status = run_git(source, 'status', '--porcelain=v1').stdout
            dest_status = run_git(dest, 'status', '--porcelain=v1').stdout
            assert source_status == dest_status, (source_status, dest_status)
            assert (dest / '.git' / 'lanxi' / 'handoff.json').is_file()

            # 设备 B：不同 CODEX_HOME 装入原线程，先核对历史与封存记录逐字节一致。
            binding = prepare_resume(dest, home_b)
            assert binding and Path(binding['cwd']).resolve() == dest.resolve(), binding
            session_b_file, = find_session(home_b, sid_a)
            proof = verify_installed_checkpoint(
                dest, home_b, PROJECT, sid_a, turn_a, sha_file(session_b_file), dest,
            )
            assert proof['thread_id'] == sid_a and proof['last_completed_turn_id'] == turn_a
            session_b_before = session_b_file.read_bytes()
            assert session_b_before == session_a, '恢复后的历史与封存记录不一致'
            sid_b, last_turn_before, history_cwd = session_info(session_b_before)
            assert sid_b == sid_a and last_turn_before == turn_a, (sid_b, last_turn_before)
            assert Path(history_cwd).resolve() == source.resolve(), history_cwd
            marker_before = (dest / 'marker.txt').read_bytes()
            before_b_lines = [line for line in marker_before.decode('utf-8').splitlines() if line]

            # B 轮：resume 原线程 ID，在 B 的绝对目录追加 B。
            native_b = native_turn(exe, home_b, dest, port, prompt_b, thread=sid_a, timeout=timeout,
                                   real_login=args.real_login, model=args.model)
            assert native_b['thread'] == sid_a, (native_b['thread'], sid_a)
            assert 'B-done' in native_b['replies'], native_b['replies']
            session_b = session_b_file.read_bytes()
            assert session_b.startswith(session_a), 'B 轮改写了 A 的已封存历史'
            _, turn_b, cwd_b = session_info(session_b)
            assert turn_b != turn_a, (turn_b, turn_a)
            assert Path(cwd_b).resolve() == dest.resolve(), (cwd_b, dest)
            lines = marker_lines(dest / 'marker.txt')
            assert lines == ['A-marker', 'B-marker'], lines
            b_marker_after_b_bytes = (dest / 'marker.txt').read_bytes()
            assert (dest / 'marker.txt').read_text(encoding='utf-8').count('A-marker') == 1

            # 工具调用输出必须各自报告真实执行目录；A 的 marker 在 B 结束后保持不变。
            a_after_b_lines = marker_lines(source / 'marker.txt')
            a_marker_after_b_bytes = (source / 'marker.txt').read_bytes()
            a_marker_after_b = sha_file(source / 'marker.txt')
            assert a_after_b_lines == ['A-marker'], a_after_b_lines
            assert a_marker_after_b == a_marker_after_a, (a_marker_after_b, a_marker_after_a)
            executions_b = tool_executions(session_b)
            a_execs = [e for e in executions_b if 'A-marker' in e['command']]
            b_execs = [e for e in executions_b if 'B-marker' in e['command']]
            assert len(a_execs) == 1 and len(b_execs) == 1, executions_b
            b_exec = b_execs[0]
            assert a_execs[0]['cwd'] and Path(a_execs[0]['cwd']).resolve() == source.resolve(), a_execs[0]
            assert b_exec['cwd'] and Path(b_exec['cwd']).resolve() == dest.resolve(), b_exec
            assert a_execs[0]['call_id'] != b_exec['call_id']
            a_exec_cwd = str(Path(a_execs[0]['cwd']).resolve())
            b_exec_cwd = str(Path(b_exec['cwd']).resolve())
            a_exec_matches = Path(a_execs[0]['cwd']).resolve() == source.resolve()
            b_exec_matches = Path(b_exec['cwd']).resolve() == dest.resolve()

            # 回环夹具可核对 B 轮发给模型的输入；真实登录模式只核对持久会话与工具输出。
            resume_request = None
            full_b_request = None
            prior_outputs = []
            prior_calls = []
            if not args.real_login:
                b_requests = [r for r in STATE.requests if r['label'] == 'B' and not r['followup']]
                assert b_requests, STATE.requests
                resume_request = b_requests[0]
                assert resume_request['prior_turn_a_token'], 'B 的模型请求未包含 A 的历史'
                with STATE.lock:
                    full_requests = list(STATE.full_requests)
                for request in full_requests:
                    if _label(request) == 'B' and not _has_tool_output(request):
                        full_b_request = request
                        break
                assert full_b_request is not None
                prior_outputs = [item for item in full_b_request.get('input', [])
                                 if isinstance(item, dict) and item.get('type') == 'function_call_output']
                prior_calls = [item for item in full_b_request.get('input', [])
                               if isinstance(item, dict) and item.get('type') == 'function_call']

            checks = dict(
                same_thread=native_b['thread'] == sid_a,
                history_prefix_byte_identical=session_b.startswith(session_a),
                a_completed_turn_present=turn_a.encode() in session_b,
                new_turn_distinct=turn_b != turn_a,
                new_turn_cwd_is_b=str(Path(cwd_b).resolve()) == str(dest.resolve()),
                marker_a_then_b=lines == ['A-marker', 'B-marker'],
                old_tool_call_not_replayed=len(a_execs) == 1 and lines.count('A-marker') == 1,
                a_tool_ran_in_a_dir=a_exec_matches,
                b_tool_ran_in_b_dir=b_exec_matches,
                a_marker_unchanged_after_b=a_marker_after_a == a_marker_after_b,
                git_head_matches=head_a == restore_receipt['head'],
                git_status_matches=source_status == dest_status,
            )
            if not args.real_login:
                checks['b_model_request_contains_a_history'] = resume_request['prior_turn_a_token']
            unverified = [
                '第二台物理 Windows 设备与独立登录身份',
                'Codex CLI 0.169.1（本机实测 0.172.0；HANDOFF 的 advance_session 仅验证 0.169.1）',
            ]
            if args.real_login:
                unverified.insert(0, '同一登录账户的两个隔离 CODEX_HOME；独立第二登录账号未验证')
                backend = '真实 ChatGPT 登录（本机 auth.json 的隔离副本，同一账户）'
            else:
                unverified.insert(0, '真实已登录 Codex 模型服务（本用例使用本地回环 Responses 夹具）')
                backend = '本机回环 Responses 夹具（非真实模型服务）'

            result = dict(
                case='C0 原线程跨目录接续',
                run_id=run_id,
                executed_at_utc=datetime.now(timezone.utc).isoformat(),
                environment=dict(
                    codex_cli=codex_version,
                    git=subprocess.check_output(['git', '--version'], text=True, encoding='utf-8').strip(),
                    python=sys.version.split()[0],
                    platform=platform.platform(),
                    model_backend=backend,
                    model=args.model if args.real_login else 'gpt-5.4',
                    real_login=args.real_login,
                    sandbox='danger-full-access（一次性隔离夹具目录）',
                ),
                devices=dict(
                    A=dict(identity='office', codex_home=str(home_a), project=str(source),
                           base_sha=base, head_sha=head_a, thread=sid_a, turn=turn_a, cwd=cwd_a),
                    B=dict(identity='laptop', codex_home=str(home_b), project=str(dest),
                           head_sha=run_git(dest, 'rev-parse', 'HEAD').stdout.strip(), thread=sid_a,
                           turn=turn_b, cwd=cwd_b),
                ),
                thread=sid_a,
                turns=dict(a=turn_a, b=turn_b),
                paths=dict(package=str(package), evidence=str(evidence)),
                marker=dict(
                    after_a=dict(lines=a_after_a_lines, sha256=a_marker_after_a),
                    before_b=dict(lines=before_b_lines, sha256=b_marker_before_sha),
                    after_b=dict(lines=lines, sha256=sha_file(dest / 'marker.txt')),
                    a_after_b=dict(lines=a_after_b_lines, sha256=a_marker_after_b),
                    a_unchanged_after_b=a_marker_after_a == a_marker_after_b,
                    a_occurrences_after_b=lines.count('A-marker'),
                    b_occurrences_after_b=lines.count('B-marker'),
                ),
                execution_paths=dict(
                    A=dict(call_id=a_execs[0]['call_id'], command=a_execs[0]['command'],
                           output_cwd=a_exec_cwd, expected_cwd=str(source.resolve()),
                           matches=a_exec_matches),
                    B=dict(call_id=b_exec['call_id'], command=b_exec['command'],
                           output_cwd=b_exec_cwd, expected_cwd=str(dest.resolve()),
                           matches=b_exec_matches),
                ),
                checks=checks,
                fixture_requests=STATE.requests if not args.real_login else [],
                b_request_history=None if args.real_login else dict(
                    input_items=len(full_b_request.get('input', [])),
                    prior_function_calls=len(prior_calls),
                    prior_function_call_outputs=len(prior_outputs),
                    contains_turn_a_prompt=resume_request['prior_turn_a_token'],
                ),
                capture_receipt=capture_receipt,
                restore_receipt=restore_receipt,
                unverified=unverified,
            )

            # 证据：契约会话、前后 marker、两个 CLI 输出、请求摘要和哈希。
            evidence.mkdir(parents=True)
            shutil.copyfile(session_a_file, evidence / 'a-session.jsonl')
            shutil.copyfile(session_b_file, evidence / 'b-session-after.jsonl')
            shutil.copyfile(dest / '.git' / 'lanxi' / 'handoff.json', evidence / 'handoff.json')
            (evidence / 'b-session-before-b.jsonl').write_bytes(session_b_before)
            (evidence / 'marker-before-b.txt').write_bytes(marker_before)
            (evidence / 'a-marker-after-a.txt').write_bytes(a_marker_after_a_bytes)
            (evidence / 'a-marker-after-b.txt').write_bytes(a_marker_after_b_bytes)
            (evidence / 'b-marker-after-b.txt').write_bytes(b_marker_after_b_bytes)
            (evidence / 'stdout-a.jsonl').write_text(native_a['stdout'], encoding='utf-8')
            (evidence / 'stdout-b.jsonl').write_text(native_b['stdout'], encoding='utf-8')
            (evidence / 'stderr-a.txt').write_text(native_a['stderr'], encoding='utf-8')
            (evidence / 'stderr-b.txt').write_text(native_b['stderr'], encoding='utf-8')
            (evidence / 'tool-executions.json').write_text(json.dumps(dict(
                A=executions_a, B=executions_b), indent=2, ensure_ascii=False), encoding='utf-8')
            if not args.real_login:
                (evidence / 'fixture-requests.json').write_text(
                    json.dumps(STATE.requests, indent=2, ensure_ascii=False), encoding='utf-8')
                (evidence / 'b-resume-request.json').write_text(
                    json.dumps(sanitized_request(full_b_request), indent=2, ensure_ascii=False), encoding='utf-8')
            (evidence / 'capture-receipt.json').write_text(
                json.dumps(capture_receipt, indent=2, ensure_ascii=False), encoding='utf-8')
            (evidence / 'restore-receipt.json').write_text(
                json.dumps(restore_receipt, indent=2, ensure_ascii=False), encoding='utf-8')
            (evidence / 'git-status-a.txt').write_text(source_status, encoding='utf-8')
            (evidence / 'git-status-b.txt').write_text(dest_status, encoding='utf-8')
            (evidence / 'git-log-base-head.txt').write_text(
                run_git(source, 'log', '--format=%H %s', f'{base}..{head_a}').stdout, encoding='utf-8')
            (evidence / 'commands.txt').write_text(
                '\n'.join([
                    'A: ' + subprocess.list2cmdline(native_a['argv']),
                    f'capture: handoff.capture(repo={source}, home={home_a}, project={PROJECT}, '
                    f'base={base}, thread={sid_a}, includes=[], output={package})',
                    f'restore: handoff.restore(package={package}, sha256={capture_receipt["sha256"]}, '
                    f'project={PROJECT}, seed={seed}, dest={dest})',
                    f'prepare_resume: handoff.prepare_resume(cwd={dest}, home={home_b})',
                    'tool command (relative marker path): ' + a_exec['command'],
                    'B: ' + subprocess.list2cmdline(native_b['argv']),
                ]) + '\n', encoding='utf-8')
            evidence_files = {path.name: dict(path=str(path), sha256=sha_file(path))
                              for path in sorted(evidence.iterdir()) if path.is_file()}
            result['evidence'] = dict(dir=str(evidence), files=evidence_files)

            (evidence / 'result.json').write_text(json.dumps(result, indent=2, ensure_ascii=False), encoding='utf-8')
            checksums = '\n'.join(f'{sha_file(path)}  {path.name}'
                                  for path in sorted(evidence.iterdir()) if path.is_file())
            (evidence / 'sha256sums.txt').write_text(checksums + '\n', encoding='utf-8')

            print(json.dumps(dict(
                status='passed',
                thread=sid_a,
                turns=dict(a=turn_a, b=turn_b),
                cwd_a=cwd_a,
                cwd_b=cwd_b,
                marker=lines,
                evidence=str(evidence),
                checks=result['checks'],
            ), ensure_ascii=False, indent=2))
        finally:
            if server is not None:
                server.shutdown()
                server.server_close()
            if thread is not None:
                thread.join(5)

    finally:
        remove_credentials(auth_copies)


if __name__ == '__main__':
    main()
