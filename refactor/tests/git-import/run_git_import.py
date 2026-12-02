#!/usr/bin/env python3
"""A0 · Git 工作状态恢复的可重复隔离用例。

构造两个独立夹具，并调用 R51 现成的 ``handoff.py`` 命令行入口：

1. 正常交接：源仓库 A 含一个未推送提交、同一文件 ``note.txt`` 的已暂存与
   未暂存两层修改、一个删除、一个明确选入的未跟踪文件，另有未选入的
   未跟踪文件和忽略文件作为反例。种子仓库 B 只持有共同提交。较旧备份
   为共同基线的归档快照。封存后在尚不存在的新目录恢复，逐项比较分支、
   HEAD、未推送提交序列、索引树、暂存层、工作树字节、删除状态、选入
   文件及其保留的未跟踪状态。
2. 未解决合并：另一个仓库留在 ``git merge`` 冲突现场，封存必须被拒绝，
   且源目录逐字节保留。

运行记录、差异清单和 JSON/Markdown 报告写入 ``evidence/``；每次运行的
完整夹具保留在 ``build/<run-id>/``（该目录由同目录 .gitignore 排除）。
"""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
import os
import platform
import shlex
import shutil
import subprocess
import sys
import time
import traceback
import uuid
import zipfile
from datetime import datetime
from pathlib import Path

SCRIPT = Path(__file__).resolve()
SCRIPT_DIR = SCRIPT.parent
REPO_ROOT = SCRIPT.parents[3]
DEFAULT_HANDOFF = REPO_ROOT / 'handoff.py'
DEFAULT_EVIDENCE = SCRIPT_DIR / 'evidence'
DEFAULT_BUILD = SCRIPT_DIR / 'build'

PROJECT = 'a0-git-import'
BRANCH = 'feature'
SELECTED = 'notes/a0-note.md'
UNSELECTED = 'notes/private.txt'
IGNORED = 'ignored.log'
NOTE = 'note.txt'
REMOVE = 'remove.txt'
INDEX_VERSION = b'index-version\n'
WORKTREE_VERSION = b'worktree-version\n'
BASELINE_VERSION = b'baseline-version\n'

FIXTURE_ENV = {
    **os.environ,
    'GIT_CONFIG_NOSYSTEM': '1',
    'GIT_CONFIG_GLOBAL': os.devnull,
    'GIT_ATTR_NOSYSTEM': '1',
    'GIT_TERMINAL_PROMPT': '0',
}
HANDOFF_ENV = {**FIXTURE_ENV, 'PYTHONIOENCODING': 'utf-8', 'PYTHONUTF8': '1'}


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def file_sha(path: Path):
    if not path.is_file():
        return None
    return sha256_bytes(path.read_bytes())


def display(value) -> str:
    return 'absent' if value is None else value


class Runner:
    """执行命令并同时把命令、退出码和输出写入 commands.log。"""

    def __init__(self, log_path: Path):
        self.log_path = log_path
        self.log = log_path.open('w', encoding='utf-8', newline='\n')
        self.records = []
        self.log.write('# A0 git-import command log\n')
        self.log.write(f'# generated: {datetime.now().isoformat(timespec="seconds")}\n\n')

    def close(self):
        self.log.close()

    def run(self, argv, cwd=None, env=None):
        cwd = None if cwd is None else str(cwd)
        proc = subprocess.run([str(item) for item in argv], cwd=cwd, env=env or FIXTURE_ENV,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        stdout = proc.stdout.decode('utf-8', 'replace')
        stderr = proc.stderr.decode('utf-8', 'replace')
        record = {'argv': [str(item) for item in argv], 'cwd': cwd,
                  'returncode': proc.returncode,
                  'stdout': stdout, 'stderr': stderr}
        self.records.append(record)
        quoted = ' '.join(shlex.quote(str(item)) for item in argv)
        self.log.write(f'$ {quoted}\n')
        self.log.write(f'  cwd: {cwd or os.getcwd()}\n')
        self.log.write(f'  exit: {proc.returncode}\n')
        if stdout:
            clean = stdout.rstrip('\n').replace('\0', '\\0').replace('\n', '\n    ')
            self.log.write('  stdout:\n    ' + clean + '\n')
        if stderr:
            clean = stderr.rstrip('\n').replace('\0', '\\0').replace('\n', '\n    ')
            self.log.write('  stderr:\n    ' + clean + '\n')
        self.log.write('\n')
        self.log.flush()
        return proc

    def git(self, repo, *args, optional=False):
        proc = self.run(['git', '-C', str(repo), *args], cwd=repo, env=FIXTURE_ENV)
        if proc.returncode and not optional:
            raise RuntimeError(f'git {" ".join(map(str, args))} 失败：'
                               f'{proc.stderr.decode("utf-8", "replace").strip()}')
        return proc.stdout.decode('utf-8', 'replace')

    def handoff(self, *args):
        return self.run([sys.executable, str(HANDOFF), *args], cwd=REPO_ROOT, env=HANDOFF_ENV)


def z_names(data: str):
    return [item for item in data.split('\0') if item]


def parse_status(raw: str):
    entries = []
    for item in z_names(raw):
        entries.append({'code': item[:2], 'path': item[3:]})
    return sorted(entries, key=lambda entry: (entry['path'], entry['code']))


def tree_hashes(root: Path):
    result = {}
    for path in root.rglob('*'):
        if path.is_file() and '.git' not in path.relative_to(root).parts:
            result[path.relative_to(root).as_posix()] = sha256_bytes(path.read_bytes())
    return dict(sorted(result.items()))


def write_thread_home(home: Path, repo: Path, thread: str, turn: str):
    """写入一个完整的原生会话 JSONL 夹具；A0 只验证 Git，真实接续由 C0 验证。"""
    stamp = '2026-12-02T08:10:00.000Z'
    folder = home / 'sessions' / '2026' / '12' / '02'
    folder.mkdir(parents=True, exist_ok=True)
    rollout = folder / f'rollout-2026-12-02T08-10-00-{thread}.jsonl'
    events = [
        ('session_meta', dict(id=thread, timestamp=stamp, cwd=str(repo), originator='codex_cli_rs',
                              cli_version='0.169.1', source='cli', model_provider='openai')),
        ('event_msg', dict(type='task_started', turn_id=turn)),
        ('event_msg', dict(type='user_message', message='A0 fixture input', images=[])),
        ('event_msg', dict(type='agent_message', message='A0 fixture reply')),
        ('event_msg', dict(type='task_complete', turn_id=turn, last_agent_message='A0 fixture reply')),
    ]
    body = b''.join((json.dumps(dict(timestamp=stamp, type=kind, payload=payload))
                     + '\n').encode('utf-8') for kind, payload in events)
    rollout.write_bytes(body)
    return rollout


def init_repo(runner: Runner, path: Path, branch: str):
    path.mkdir()
    runner.git(path, 'init', '--quiet', '-b', branch)
    runner.git(path, 'config', 'user.name', 'A0 fixture')
    runner.git(path, 'config', 'user.email', 'a0@example.invalid')
    runner.git(path, 'config', 'core.autocrlf', 'false')
    runner.git(path, 'config', 'core.eol', 'lf')
    runner.git(path, 'config', 'core.safecrlf', 'false')
    runner.git(path, 'config', 'commit.gpgsign', 'false')


def commit_all(runner: Runner, repo: Path, message: str):
    runner.git(repo, 'add', '--all')
    runner.git(repo, 'commit', '--quiet', '-m', message)
    return runner.git(repo, 'rev-parse', 'HEAD').strip()


def build_working_fixture(runner: Runner, root: Path):
    """建立源仓库 A、种子仓库 B、较旧备份和线程夹具，并保存源端观测值。"""
    source = root / 'source-A'
    init_repo(runner, source, BRANCH)
    (source / NOTE).write_bytes(BASELINE_VERSION)
    (source / REMOVE).write_bytes(b'remove-me\n')
    (source / 'kept.txt').write_bytes(b'kept-baseline\n')
    (source / '.gitignore').write_bytes(b'ignored.*\n')
    base = commit_all(runner, source, 'shared baseline')

    seed = root / 'seed-B'
    runner.run(['git', 'clone', '--quiet', '--no-local', str(source), str(seed)],
               cwd=root, env=FIXTURE_ENV)
    runner.git(seed, 'config', 'core.autocrlf', 'false')
    runner.git(seed, 'config', 'core.eol', 'lf')
    runner.git(seed, 'remote', 'remove', 'origin')
    seed_before = {
        'head': runner.git(seed, 'rev-parse', 'HEAD').strip(),
        'status': parse_status(runner.git(seed, 'status', '--porcelain=v1', '-z')),
        'commits': runner.git(seed, 'rev-list', '--count', 'HEAD').strip(),
        'remotes': [line for line in runner.git(seed, 'remote').splitlines() if line],
    }

    backup_zip = root / 'older-backup.zip'
    runner.git(source, 'archive', '--format=zip', f'--output={backup_zip}', base)
    backup_dir = root / 'older-backup'
    backup_dir.mkdir()
    with zipfile.ZipFile(backup_zip) as archive:
        archive.extractall(backup_dir)

    (source / 'local.txt').write_bytes(b'unpushed-local\n')
    unpushed = commit_all(runner, source, 'unpushed: add local.txt')

    (source / NOTE).write_bytes(INDEX_VERSION)
    runner.git(source, 'add', '--', NOTE)
    (source / NOTE).write_bytes(WORKTREE_VERSION)
    (source / REMOVE).unlink()
    (source / 'notes').mkdir()
    (source / SELECTED).write_bytes('选入的未跟踪文件\n'.encode('utf-8'))
    (source / UNSELECTED).write_bytes(b'not selected\n')
    (source / IGNORED).write_bytes(b'ignored fixture\n')

    thread_a, turn_a = str(uuid.uuid4()), str(uuid.uuid4())
    home_a = root / 'home-A'
    write_thread_home(home_a, source, thread_a, turn_a)

    source_snapshot = tree_hashes(source)
    observation = observe(runner, source, base, thread_a)
    return dict(source=source, seed=seed, backup_zip=backup_zip, backup_dir=backup_dir,
                base=base, unpushed=unpushed, home_a=home_a, thread=thread_a, turn=turn_a,
                source_snapshot=source_snapshot, observation=observation, seed_before=seed_before)


def observe(runner: Runner, repo: Path, base: str, thread: str):
    status_raw = runner.git(repo, 'status', '--porcelain=v1', '-z')
    entries = parse_status(status_raw)
    tracked = [entry for entry in entries if entry['code'] != '??']
    note_status = next((entry['code'] for entry in entries if entry['path'] == NOTE), None)
    remove_status = next((entry['code'] for entry in entries if entry['path'] == REMOVE), None)
    tracked_paths = z_names(runner.git(repo, 'ls-files', '-z'))
    others = z_names(runner.git(repo, 'ls-files', '--others', '--exclude-standard', '-z'))
    stage_raw = runner.git(repo, 'ls-files', '-v', '--stage', '-z')
    stage_entries = z_names(stage_raw)
    index_stage_hash = sha256_bytes(
        ''.join(entry[2:] + '\0' for entry in stage_entries).encode('utf-8'))

    def blob(spec):
        proc = runner.run(['git', '-C', str(repo), 'show', spec], cwd=repo, env=FIXTURE_ENV)
        return None if proc.returncode else proc.stdout.decode('utf-8', 'replace')

    note_worktree = (repo / NOTE).read_bytes() if (repo / NOTE).is_file() else None
    note_index = blob(':' + NOTE)
    head_note = blob('HEAD:' + NOTE)
    return {
        'branch': runner.git(repo, 'branch', '--show-current').strip(),
        'head': runner.git(repo, 'rev-parse', 'HEAD').strip(),
        'head_tree': runner.git(repo, 'rev-parse', 'HEAD^{tree}').strip(),
        'history_since_base': [line for line in runner.git(
            repo, 'log', '--format=%H', f'{base}..HEAD').splitlines() if line],
        'index_tree': runner.git(repo, 'write-tree').strip(),
        'index_stage_hash': index_stage_hash,
        'index_note': note_index,
        'index_note_sha256': display(None if note_index is None else sha256_bytes(note_index.encode('utf-8'))),
        'worktree_note': None if note_worktree is None else note_worktree.decode('utf-8'),
        'worktree_note_sha256': display(None if note_worktree is None else sha256_bytes(note_worktree)),
        'head_note_sha256': display(None if head_note is None else sha256_bytes(head_note.encode('utf-8'))),
        'note_status': note_status,
        'remove_status': remove_status,
        'remove_present': (repo / REMOVE).is_file(),
        'status': entries,
        'tracked_status': tracked,
        'status_raw': status_raw,
        'tracked_paths': sorted(tracked_paths),
        'untracked_files': sorted(others),
        'selected': {
            'present': (repo / SELECTED).is_file(),
            'sha256': file_sha(repo / SELECTED),
            'untracked': SELECTED in others,
            'stage_entries': [entry for entry in stage_entries if entry.split('\t', 1)[1] == SELECTED]
                              if SELECTED in tracked_paths else [],
        },
        'unselected_present': (repo / UNSELECTED).is_file(),
        'ignored_present': (repo / IGNORED).is_file(),
        'remotes': [line for line in runner.git(repo, 'remote').splitlines() if line],
        'thread': thread,
    }


def add_check(report, name, ok, expected, actual, detail=None):
    item = {'name': name, 'pass': bool(ok), 'expected': expected, 'actual': actual}
    if detail:
        item['detail'] = detail
    report['checks'].append(item)


def read_json(path: Path):
    with path.open('r', encoding='utf-8') as stream:
        return json.load(stream)


def inspect_package(package: Path):
    with zipfile.ZipFile(package) as archive:
        members = archive.namelist()
        manifest = json.loads(archive.read('manifest.json'))
        objects = {}
        for key, digest in manifest['objects'].items():
            data = archive.read(key)
            objects[key] = {'sha256': sha256_bytes(data), 'size': len(data),
                            'declared': digest, 'match': sha256_bytes(data) == digest}
    return {'members': members, 'manifest': manifest, 'objects': objects}


def run_capture(runner: Runner, repo: Path, home: Path, base: str, thread: str,
                package: Path, includes):
    args = ['capture', '--codex-home', str(home), '--project', PROJECT,
            '--repo', str(repo), '--base', base, '--thread', thread, '--out', str(package)]
    for item in includes:
        args.extend(['--include', item])
    return runner.handoff(*args)


def run_restore(runner: Runner, package: Path, digest: str, seed: Path, dest: Path):
    return runner.handoff('restore', '--project', PROJECT, '--package', str(package),
                          '--sha256', digest, '--seed', str(seed), '--dest', str(dest))


def path_manifest(runner: Runner, source: Path, backup_dir: Path, restored: Path, source_obs):
    """按路径列出较旧备份、源端 HEAD/索引/工作树、采用来源、期望与实测。"""
    special = {SELECTED, UNSELECTED, IGNORED}
    paths = sorted(set(source_obs['tracked_paths']) | special)
    restored_files = tree_hashes(restored)
    rows = []
    for path in paths:
        backup_sha = file_sha(backup_dir / path)
        head_sha = file_sha_from_blob(runner, source, 'HEAD:' + path) if path in source_obs['tracked_paths'] else None
        index_sha = file_sha_from_blob(runner, source, ':' + path) if path in source_obs['tracked_paths'] else None
        source_sha = file_sha(source / path)
        if path == SELECTED:
            adopted = '源端 A 工作树（明确 --include 选入）'
        elif path == UNSELECTED:
            adopted = '不纳入交接（未选入）'
        elif path == IGNORED:
            adopted = '不纳入交接（忽略文件）'
        elif source_sha is not None:
            adopted = '源端 A 工作树'
        else:
            adopted = '源端 A 删除意图'
        expected = source_sha if path not in (UNSELECTED, IGNORED) else None
        restored = restored_files.get(path)
        rows.append({'path': path, 'older_backup': display(backup_sha), 'source_head': display(head_sha),
                     'source_index': display(index_sha), 'source_worktree': display(source_sha),
                     'adopted': adopted, 'expected_restored': display(expected),
                     'restored': display(restored),
                     'pass': expected == restored})
    return rows


def file_sha_from_blob(runner: Runner, repo: Path, spec: str):
    proc = runner.run(['git', '-C', str(repo), 'show', spec], cwd=repo, env=FIXTURE_ENV)
    return None if proc.returncode else sha256_bytes(proc.stdout)


def verify_normal_case(runner: Runner, report, fixture, package: Path, dest: Path):
    source = fixture['source']
    base = fixture['base']
    source_obs = fixture['observation']
    thread, turn = fixture['thread'], fixture['turn']

    package.parent.mkdir(parents=True, exist_ok=True)
    capture_proc = run_capture(runner, source, fixture['home_a'], base, thread, package, [SELECTED])
    add_check(report, 'capture 退出码为 0', capture_proc.returncode == 0, 0, capture_proc.returncode,
              capture_proc.stderr.decode('utf-8', 'replace').strip())
    if capture_proc.returncode != 0:
        return None
    capture_result = json.loads(capture_proc.stdout.decode('utf-8'))
    independent_digest = file_sha(package)
    add_check(report, '封存包 SHA-256（独立计算）', independent_digest == capture_result['sha256'],
              capture_result['sha256'], independent_digest)
    add_check(report, '封存包位于项目之外且存在', package.is_file() and not package.is_relative_to(source),
              '项目外新文件', str(package))
    add_check(report, '封存回执 HEAD 与源端一致', capture_result['head'] == source_obs['head'],
              source_obs['head'], capture_result['head'])
    add_check(report, '封存回执线程与轮次一致', (capture_result['thread'], capture_result['turn']) == (thread, turn),
              [thread, turn], [capture_result['thread'], capture_result['turn']])

    source_after_capture = tree_hashes(source)
    add_check(report, '封存后源端工作树未变', fixture['source_snapshot'] == source_after_capture,
              '逐文件 SHA-256 不变', '发生差异' if fixture['source_snapshot'] != source_after_capture else '不变')
    source_obs_after = observe(runner, source, base, thread)
    add_check(report, '封存后源端状态与索引未变',
              {k: source_obs[k] for k in ('head', 'index_tree', 'status', 'index_stage_hash')}
              == {k: source_obs_after[k] for k in ('head', 'index_tree', 'status', 'index_stage_hash')},
              'HEAD/索引树/状态/索引散列一致', '发生差异'
              if source_obs != source_obs_after else '一致')

    package_info = inspect_package(package)
    manifest = package_info['manifest']
    add_check(report, '清单基线为共同提交', manifest['base'] == base, base, manifest['base'])
    add_check(report, '清单分支与 HEAD', (manifest['branch'], manifest['head']) == (BRANCH, source_obs['head']),
              [BRANCH, source_obs['head']], [manifest['branch'], manifest['head']])
    add_check(report, '清单索引散列与源端一致', manifest['index_hash'] == source_obs['index_stage_hash'],
              source_obs['index_stage_hash'], manifest['index_hash'])
    add_check(report, '清单线程与轮次', (manifest['thread'], manifest['turn']) == (thread, turn),
              [thread, turn], [manifest['thread'], manifest['turn']])
    manifest_files = {entry['path'] for entry in manifest['files']}
    add_check(report, '清单文件恰为两层修改、删除与选入文件',
              manifest_files == {NOTE, REMOVE, SELECTED}, [NOTE, REMOVE, SELECTED], sorted(manifest_files))
    object_mismatches = [key for key, item in package_info['objects'].items() if not item['match']]
    add_check(report, '清单对象散列全部匹配', not object_mismatches,
              '全部匹配', '全部匹配' if not object_mismatches else object_mismatches)
    add_check(report, '清单对象集合与包内文件一致',
              set(package_info['members']) == {'manifest.json', *manifest['objects']},
              '清单即成员表', sorted(package_info['members']))
    add_check(report, '未推送提交已入包', 'commits.bundle' in manifest['objects'],
              '包含 commits.bundle', sorted(manifest['objects']))
    note_entry = next(entry for entry in manifest['files'] if entry['path'] == NOTE)
    add_check(report, '清单 note.txt 工作树对象为未暂存版本',
              package_info['objects'][note_entry['object']]['sha256'] == sha256_bytes(WORKTREE_VERSION),
              sha256_bytes(WORKTREE_VERSION), package_info['objects'][note_entry['object']]['sha256'])
    remove_entry = next(entry for entry in manifest['files'] if entry['path'] == REMOVE)
    add_check(report, '清单删除文件无工作树对象', remove_entry['object'] is None, None, remove_entry['object'])
    selected_entry = next(entry for entry in manifest['files'] if entry['path'] == SELECTED)
    add_check(report, '清单选入文件标记为新增且对象匹配',
              selected_entry['new'] and package_info['objects'][selected_entry['object']]['sha256']
              == sha256_bytes((source / SELECTED).read_bytes()),
              True, selected_entry['new'])

    dest_pre_exists = dest.exists()
    add_check(report, '恢复目标此前不存在', not dest_pre_exists, False, dest_pre_exists)
    restore_proc = run_restore(runner, package, capture_result['sha256'], fixture['seed'], dest)
    add_check(report, 'restore 退出码为 0', restore_proc.returncode == 0, 0, restore_proc.returncode,
              restore_proc.stderr.decode('utf-8', 'replace').strip())
    if restore_proc.returncode != 0:
        return capture_result
    restore_result = json.loads(restore_proc.stdout.decode('utf-8'))
    add_check(report, '恢复回执指向新目录、HEAD 与原线程',
              (restore_result['cwd'], restore_result['head'], restore_result['thread'], restore_result['turn'])
              == (str(dest), source_obs['head'], thread, turn),
              [str(dest), source_obs['head'], thread, turn],
              [restore_result['cwd'], restore_result['head'], restore_result['thread'], restore_result['turn']])

    receipt = read_json(dest / '.git' / 'lanxi' / 'handoff.json')
    add_check(report, '恢复目录回执字段完整',
              receipt['head'] == source_obs['head'] and receipt['package_sha256'] == capture_result['sha256']
              and receipt['thread'] == thread and receipt['turn'] == turn
              and receipt['included'] == [SELECTED] and receipt['cwd'] == '.',
              'head/package/thread/turn/included/cwd 匹配', receipt)
    session_sha = file_sha(dest / '.git' / 'lanxi' / 'session.jsonl')
    add_check(report, '恢复目录内会话与清单散列一致', session_sha == manifest['objects']['session.jsonl'],
              manifest['objects']['session.jsonl'], session_sha)

    restored_obs = observe(runner, dest, base, thread)

    add_check(report, '分支一致', restored_obs['branch'] == source_obs['branch'],
              source_obs['branch'], restored_obs['branch'])
    add_check(report, 'HEAD 一致', restored_obs['head'] == source_obs['head'],
              source_obs['head'], restored_obs['head'])
    add_check(report, 'HEAD 树一致', restored_obs['head_tree'] == source_obs['head_tree'],
              source_obs['head_tree'], restored_obs['head_tree'])
    add_check(report, '未推送提交序列一致', restored_obs['history_since_base'] == source_obs['history_since_base'],
              source_obs['history_since_base'], restored_obs['history_since_base'])
    add_check(report, '索引树一致（git write-tree）', restored_obs['index_tree'] == source_obs['index_tree'],
              source_obs['index_tree'], restored_obs['index_tree'])
    add_check(report, '索引散列一致', restored_obs['index_stage_hash'] == source_obs['index_stage_hash'],
              source_obs['index_stage_hash'], restored_obs['index_stage_hash'])
    add_check(report, '暂存层 note.txt 为 index-version',
              restored_obs['index_note'] == source_obs['index_note'] == INDEX_VERSION.decode(),
              INDEX_VERSION.decode(), restored_obs['index_note'])
    add_check(report, '工作树 note.txt 为 worktree-version',
              restored_obs['worktree_note_sha256'] == source_obs['worktree_note_sha256']
              == sha256_bytes(WORKTREE_VERSION),
              [sha256_bytes(WORKTREE_VERSION), WORKTREE_VERSION.decode()],
              [restored_obs['worktree_note_sha256'], restored_obs['worktree_note']])
    add_check(report, 'note.txt 两层状态均为 MM',
              restored_obs['note_status'] == source_obs['note_status'] == 'MM',
              'MM', restored_obs['note_status'])
    add_check(report, 'git status --porcelain=v1 条目一致',
              restored_obs['status'] == source_obs['status'],
              source_obs['status'], restored_obs['status'])
    add_check(report, '受控文件删除状态保留',
              not restored_obs['remove_present'] and restored_obs['remove_status'] == source_obs['remove_status'] == ' D',
              '文件不存在且状态为 " D"', [restored_obs['remove_present'], restored_obs['remove_status']])
    add_check(report, '选入未跟踪文件存在、哈希一致且仍为未跟踪',
              restored_obs['selected']['present'] and restored_obs['selected']['sha256'] == source_obs['selected']['sha256']
              and restored_obs['selected']['untracked'] and not restored_obs['selected']['stage_entries'],
              [source_obs['selected']['sha256'], True, True],
              [restored_obs['selected']['sha256'], restored_obs['selected']['present'],
               restored_obs['selected']['untracked']])
    add_check(report, '未选入的未跟踪文件未被带入', not restored_obs['unselected_present'],
              False, restored_obs['unselected_present'])
    add_check(report, '忽略文件未被带入', not restored_obs['ignored_present'],
              False, restored_obs['ignored_present'])
    add_check(report, '恢复仓库未带远程', restored_obs['remotes'] == [], [], restored_obs['remotes'])

    staged_diff = runner.git(dest, 'diff', '--cached', '--', NOTE)
    unstaged_diff = runner.git(dest, 'diff', '--', NOTE)
    add_check(report, '恢复后暂存层差异为 index-version', '+index-version' in staged_diff,
              '+index-version', staged_diff.strip())
    add_check(report, '恢复后未暂存层差异为 worktree-version', '+worktree-version' in unstaged_diff,
              '+worktree-version', unstaged_diff.strip())

    seed_after = {
        'head': runner.git(fixture['seed'], 'rev-parse', 'HEAD').strip(),
        'status': parse_status(runner.git(fixture['seed'], 'status', '--porcelain=v1', '-z')),
        'commits': runner.git(fixture['seed'], 'rev-list', '--count', 'HEAD').strip(),
        'remotes': [line for line in runner.git(fixture['seed'], 'remote').splitlines() if line],
    }
    add_check(report, '种子仓库 B 未被修改', seed_after == fixture['seed_before'],
              fixture['seed_before'], seed_after)

    source_final = tree_hashes(source)
    add_check(report, '恢复后源端目录仍逐字节保留', source_final == fixture['source_snapshot'],
              '逐文件 SHA-256 不变', '发生差异' if source_final != fixture['source_snapshot'] else '不变')

    rows = path_manifest(runner, source, fixture['backup_dir'], dest, source_obs)
    report['path_manifest'] = rows
    bad_paths = [row['path'] for row in rows if not row['pass']]
    add_check(report, '差异清单逐路径匹配', not bad_paths,
              '全部路径期望=实测', '全部匹配' if not bad_paths else bad_paths)

    report['capture'] = capture_result
    report['restore'] = restore_result
    report['manifest'] = manifest
    report['package'] = {'path': str(package), 'sha256': capture_result['sha256'],
                         'members': [{'name': name, 'size': package_info['objects'].get(name, {}).get('size')}
                                     for name in package_info['members']]}
    report['restored_observation'] = restored_obs
    return capture_result


def build_merge_fixture(runner: Runner, root: Path):
    """制造未解决合并；封存必须被拒绝且源目录保持原样。"""
    repo = root / 'merge-source'
    init_repo(runner, repo, 'main')
    (repo / 'conflict.txt').write_bytes(b'base\n')
    base = commit_all(runner, repo, 'merge baseline')
    runner.git(repo, 'switch', '--quiet', '-c', 'left')
    (repo / 'conflict.txt').write_bytes(b'left-version\n')
    commit_all(runner, repo, 'left change')
    runner.git(repo, 'switch', '--quiet', 'main')
    (repo / 'conflict.txt').write_bytes(b'right-version\n')
    commit_all(runner, repo, 'right change')
    merge = runner.git(repo, 'merge', '--no-ff', 'left', optional=True)
    merge_proc = runner.records[-1]
    if merge_proc['returncode'] != 1:
        raise RuntimeError('未能构造未解决合并')

    thread, turn = str(uuid.uuid4()), str(uuid.uuid4())
    home = root / 'home-merge'
    write_thread_home(home, repo, thread, turn)

    state = {
        'files': tree_hashes(repo),
        'status': parse_status(runner.git(repo, 'status', '--porcelain=v1', '-z')),
        'unmerged': z_names(runner.git(repo, 'ls-files', '--unmerged', '-z')),
        'merge_head': (repo / '.git' / 'MERGE_HEAD').is_file(),
        'merge_head_content': (repo / '.git' / 'MERGE_HEAD').read_text(encoding='utf-8')
                              if (repo / '.git' / 'MERGE_HEAD').is_file() else None,
        'conflict_content': (repo / 'conflict.txt').read_bytes(),
    }
    return dict(repo=repo, base=base, home=home, thread=thread, turn=turn, state=state, merge=merge)


def verify_merge_case(runner: Runner, report, fixture):
    repo = fixture['repo']
    package = repo.parent / 'merge-blocked.zip'
    proc = run_capture(runner, repo, fixture['home'], fixture['base'], fixture['thread'], package, [])
    stderr = proc.stderr.decode('utf-8', 'replace').strip()
    add_check(report, '未解决合并时 capture 被拒绝', proc.returncode == 1, 1, proc.returncode)
    add_check(report, '拒绝原因指向未结束的 Git 操作', '请先结束正在进行的 Git 操作' in stderr,
              '包含“请先结束正在进行的 Git 操作”', stderr)
    add_check(report, '未解决合并未生成封存包', not package.exists(), '不存在', package.exists())

    state_after = {
        'files': tree_hashes(repo),
        'status': parse_status(runner.git(repo, 'status', '--porcelain=v1', '-z')),
        'unmerged': z_names(runner.git(repo, 'ls-files', '--unmerged', '-z')),
        'merge_head': (repo / '.git' / 'MERGE_HEAD').is_file(),
        'merge_head_content': (repo / '.git' / 'MERGE_HEAD').read_text(encoding='utf-8')
                              if (repo / '.git' / 'MERGE_HEAD').is_file() else None,
        'conflict_content': (repo / 'conflict.txt').read_bytes(),
    }
    add_check(report, '拒绝后源目录逐字节保留', fixture['state']['files'] == state_after['files'],
              '逐文件 SHA-256 不变', '发生差异' if fixture['state']['files'] != state_after['files'] else '不变')
    add_check(report, '拒绝后冲突状态保留',
              {k: fixture['state'][k] for k in ('status', 'unmerged', 'merge_head', 'merge_head_content')}
              == {k: state_after[k] for k in ('status', 'unmerged', 'merge_head', 'merge_head_content')},
              '冲突条目、MERGE_HEAD 与状态一致', state_after['status'])
    add_check(report, '冲突标记仍在工作树',
              b'<<<<<<<' in state_after['conflict_content'] and b'>>>>>>>' in state_after['conflict_content'],
              '包含冲突标记', state_after['conflict_content'].decode('utf-8', 'replace').strip())
    report['merge_block'] = {
        'repo': str(repo), 'base': fixture['base'], 'returncode': proc.returncode, 'stderr': stderr,
        'package_exists': package.exists(), 'status_after': state_after['status'],
    }


def write_reports(report, evidence: Path, output: Path, runner: Runner):
    evidence.mkdir(parents=True, exist_ok=True)
    report['finished'] = datetime.now().isoformat(timespec='seconds')
    report['elapsed_seconds'] = round(time.monotonic() - report['_started_monotonic'], 1)
    report.pop('_started_monotonic', None)
    failed = [item for item in report['checks'] if not item['pass']]
    report['status'] = 'ERROR' if report.get('error') else ('PASS' if not failed else 'FAIL')
    report['failed_checks'] = [item['name'] for item in failed]

    json_text = json.dumps(report, ensure_ascii=False, indent=2)
    for target in (evidence / 'report.json', output / 'report.json'):
        target.write_text(json_text, encoding='utf-8')
    markdown = render_markdown(report)
    for target in (evidence / 'report.md', output / 'report.md'):
        target.write_text(markdown, encoding='utf-8')
    rows = report.get('path_manifest') or []
    for target in (evidence / 'diff-manifest.csv', output / 'diff-manifest.csv'):
        with target.open('w', encoding='utf-8-sig', newline='') as stream:
            writer = csv.writer(stream)
            writer.writerow(['path', 'older_backup', 'source_head', 'source_index', 'source_worktree',
                             'adopted', 'expected_restored', 'restored', 'pass'])
            for row in rows:
                writer.writerow([row[key] for key in ('path', 'older_backup', 'source_head', 'source_index',
                                                      'source_worktree', 'adopted', 'expected_restored',
                                                      'restored', 'pass')])
    runner.close()
    # 仓库根 .gitignore 排除了 *.log；证据副本改用 .txt 以便随候选提交。
    log_target = evidence / 'commands.txt'
    if runner.log_path.resolve() != log_target.resolve():
        shutil.copyfile(runner.log_path, log_target)


def render_markdown(report) -> str:
    lines = ['# A0 · Git 工作状态恢复运行记录', '']
    lines.append(f"- 运行 ID：`{report['run_id']}`")
    lines.append(f"- 结果：**{report['status']}**")
    lines.append(f"- 开始：{report['started']}  ·  结束：{report['finished']}  ·  耗时 {report['elapsed_seconds']}s")
    lines.append(f"- 运行时副本 HEAD：`{report['environment'].get('ticket_head', 'n/a')}`"
                 f"（分支 {report['environment'].get('ticket_branch', 'n/a')}）")
    lines.append(f"- handoff.py SHA-256：`{report['environment'].get('handoff_sha256', 'n/a')}`")
    lines.append(f"- 运行脚本 SHA-256：`{report['environment'].get('script_sha256', 'n/a')}`")
    lines.append(f"- Python：{report['environment'].get('python', 'n/a')}  ·  "
                 f"Git：{report['environment'].get('git', 'n/a')}  ·  平台：{report['environment'].get('platform', 'n/a')}")
    lines.append('')
    if report.get('error'):
        lines.extend(['## 执行错误', '', '```', report['error'], '```', ''])
    lines.extend(['## 夹具与交接摘要', ''])
    scenario = report.get('scenario') or {}
    for key, label in (('test_root', '本次测试根目录'), ('source', '源仓库 A'), ('seed', '种子仓库 B'),
                       ('older_backup', '较旧备份'), ('base', '共同提交'), ('source_head', '源端 HEAD'),
                       ('branch', '登记分支'),
                       ('thread', '线程夹具'), ('turn', '轮次'), ('include', '选入路径'),
                       ('package', '封存包'), ('restored', '恢复目录')):
        if key in scenario:
            lines.append(f'- {label}：`{scenario[key]}`')
    capture = report.get('capture') or {}
    if capture:
        lines.append(f"- 封存回执：HEAD `{capture.get('head')}`，包 SHA-256 `{capture.get('sha256')}`")
    lines.append('')
    lines.extend(['## 层级核对', '',
                  '| 核对项 | 预期 | 实测 | 结果 |', '|---|---|---|---|'])
    for item in report['checks']:
        expected = json.dumps(item['expected'], ensure_ascii=False)
        actual = json.dumps(item['actual'], ensure_ascii=False)
        result = 'PASS' if item['pass'] else '**FAIL**'
        lines.append(f'| {item["name"]} | `{expected}` | `{actual}` | {result} |')
        if item.get('detail'):
            lines.append(f'|  |  | `{item["detail"]}` |  |')
    lines.append('')
    lines.extend(['## 差异清单（较旧备份 → 源端 → 恢复目录）', '',
                  '逐路径核对。较旧备份为共同基线的 `git archive` 快照；采用来源均为源端 A 的当前状态。', '',
                  '| 路径 | 较旧备份 | 源端 HEAD | 源端索引 | 源端工作树 | 采用来源 | 期望恢复 | 实测恢复 | 结果 |',
                  '|---|---|---|---|---|---|---|---|---|'])
    for row in report.get('path_manifest') or []:
        result = 'PASS' if row['pass'] else '**FAIL**'
        lines.append('| {path} | {older_backup} | {source_head} | {source_index} | {source_worktree} | '
                     '{adopted} | {expected_restored} | {restored} | {result} |'.format(**row, result=result))
    lines.append('')
    merge = report.get('merge_block') or {}
    if merge:
        lines.extend(['## 未解决合并阻断', '',
                      f"- 独立夹具：`{merge['repo']}`，共同提交 `{merge['base']}`",
                      f"- capture 退出码：{merge['returncode']}；封存包存在：{merge['package_exists']}",
                      f"- 拒绝原因：{merge['stderr']}",
                      '- 源目录逐文件 SHA-256、冲突条目、MERGE_HEAD 与冲突标记均保持不变。', ''])
    lines.extend(['## 未验证项', ''])
    for item in report.get('unverified') or []:
        lines.append(f'- {item}')
    lines.append('')
    lines.extend(['## 复跑', '',
                  '```powershell',
                  'py -3 refactor/tests/git-import/run_git_import.py',
                  '```',
                  '',
                  '每次运行使用新的时间戳运行目录，完整夹具保留在 `refactor/tests/git-import/build/`；'
                  '证据目录中的同名前次记录会被本次覆盖，可用 `--evidence` 另行保存。'
                  '命令原始记录同时写入运行目录的 `commands.log`，证据副本为 `commands.txt`。', ''])
    return '\n'.join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--handoff', type=Path, default=DEFAULT_HANDOFF, help='R51 handoff.py 路径')
    parser.add_argument('--output', type=Path, help='本次运行夹具目录（默认 build/<时间戳>）')
    parser.add_argument('--evidence', type=Path, default=DEFAULT_EVIDENCE, help='证据与报告输出目录')
    args = parser.parse_args(argv)

    global HANDOFF
    HANDOFF = args.handoff.resolve()
    if not HANDOFF.is_file():
        parser.error(f'找不到 handoff.py：{HANDOFF}')

    stamp = datetime.now().strftime('%Y%m%d-%H%M%S')
    output = (args.output or (DEFAULT_BUILD / f'run-{stamp}')).resolve()
    if output.exists():
        counter = 1
        while True:
            candidate = output.with_name(f'{output.name}-{counter}')
            if not candidate.exists():
                output = candidate
                break
            counter += 1
    output.mkdir(parents=True)
    evidence = args.evidence.resolve()
    evidence.mkdir(parents=True, exist_ok=True)

    runner = Runner(output / 'commands.log')
    report = {
        'run_id': output.name, 'started': datetime.now().isoformat(timespec='seconds'),
        '_started_monotonic': time.monotonic(), 'status': 'RUNNING', 'checks': [],
        'unverified': [
            '真实 Codex CLI 续接与目标机执行：本单只验证 Git 层，使用现有测试同款隔离线程夹具；真实原线程接续由 C0 验证。',
            '第二台物理设备、真实备份服务与网络传输：两端为同一台机器上的独立目录。',
            'LFS、子模块、稀疏检出、特殊索引标志和在途 rebase/merge 之外的 Git 操作：R51 明确留待后续，见 docs/HANDOFF.md。',
            '恢复目录已存在、断电容灾、并发写入与超大对象：不在本单范围。',
        ],
    }
    try:
        python_version = platform.python_version()
        git_version = runner.run(['git', '--version'], env=FIXTURE_ENV).stdout.decode('utf-8').strip()
        ticket_head = runner.run(['git', '-C', str(REPO_ROOT), 'rev-parse', 'HEAD'],
                                 env=FIXTURE_ENV).stdout.decode('utf-8').strip()
        ticket_branch = runner.run(['git', '-C', str(REPO_ROOT), 'branch', '--show-current'],
                                   env=FIXTURE_ENV).stdout.decode('utf-8').strip()
        report['environment'] = {
            'python': python_version, 'git': git_version, 'platform': platform.platform(),
            'handoff': str(HANDOFF), 'handoff_sha256': file_sha(HANDOFF),
            'script_sha256': file_sha(SCRIPT), 'ticket_head': ticket_head, 'ticket_branch': ticket_branch,
            'output': str(output), 'evidence': str(evidence),
        }

        working = build_working_fixture(runner, output)
        package = output / 'sealed.zip'
        dest = output / 'restored'
        report['scenario'] = {
            'test_root': str(output),
            'source': str(working['source']), 'seed': str(working['seed']),
            'older_backup': str(working['backup_dir']), 'base': working['base'],
            'source_head': working['observation']['head'], 'branch': working['observation']['branch'],
            'thread': working['thread'], 'turn': working['turn'], 'include': SELECTED,
            'package': str(package), 'restored': str(dest),
            'older_backup_zip_sha256': file_sha(working['backup_zip']),
            'source_initial_status': working['observation']['status_raw'].replace('\0', ' / ').strip(),
        }
        verify_normal_case(runner, report, working, package, dest)

        merge_fixture = build_merge_fixture(runner, output)
        verify_merge_case(runner, report, merge_fixture)
    except Exception as exc:  # noqa: BLE001 - 记录任何失败并写出报告
        report['error'] = f'{type(exc).__name__}: {exc}'
        traceback.print_exc()
    finally:
        write_reports(report, evidence, output, runner)

    failed = report['failed_checks']
    print(f"A0 git-import: {report['status']}")
    print(f"  checks: {len(report['checks']) - len(failed)}/{len(report['checks'])} passed")
    for name in failed:
        print(f'  FAIL: {name}')
    print(f"  report: {evidence / 'report.md'}")
    if report.get('capture'):
        print(f"  package sha256: {report['capture']['sha256']}")
    return 0 if report['status'] == 'PASS' else (2 if report['status'] == 'ERROR' else 1)


HANDOFF = DEFAULT_HANDOFF

if __name__ == '__main__':
    sys.exit(main())
