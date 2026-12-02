"""用假凭据验证 C0 用例的凭据副本生命周期。

覆盖三条退出路径，均要求隔离 CODEX_HOME 中不残留 auth.json，且源凭据
文件保持不变：

1. 正常结束；
2. 第一份复制后失败（第二份目标被占用）；
3. 复制完成后、后续初始化异常。

不调用 Codex 模型，也不需要真实登录。
"""

import json
import tempfile
from pathlib import Path

import run_c0_thread_resume as runner
from run_c0_thread_resume import install_credentials, remove_credentials

FAKE = '{"token": "fake-credential-for-cleanup-check"}\n'


def exercise(mode):
    base = Path(tempfile.mkdtemp(prefix=f'c0-cred-{mode}-'))
    source = base / 'source-auth.json'
    source.write_text(FAKE, encoding='utf-8')
    homes = [base / 'device-a' / 'codex-home', base / 'device-b' / 'codex-home']
    if mode == 'after-first-copy':
        homes[1].parent.mkdir(parents=True)
        homes[1].write_text('occupied', encoding='utf-8')
    copies = []
    raised = None
    original_copy = runner.shutil.copy2
    if mode == 'first-copy-error':
        def failing_copy(*args, **kwargs):
            raise OSError('simulated first copy failure')

        runner.shutil.copy2 = failing_copy
    try:
        install_credentials(source, homes, copies)
        if mode == 'init-error':
            raise RuntimeError('simulated later initialization failure')
    except Exception as error:  # noqa: BLE001 - record the simulated failure
        raised = f'{type(error).__name__}: {error}'
    finally:
        runner.shutil.copy2 = original_copy
        remove_credentials(copies)
    residue = sorted(str(path) for path in base.rglob('auth.json'))
    source_ok = source.is_file() and source.read_text(encoding='utf-8') == FAKE
    return dict(
        mode=mode,
        copies_registered=len(copies),
        raised=raised,
        auth_residue=residue,
        source_preserved=source_ok,
        passed=not residue and source_ok,
    )


def main():
    cases = [exercise(mode) for mode in ('normal', 'first-copy-error', 'after-first-copy', 'init-error')]
    report = dict(cases=cases, passed=all(case['passed'] for case in cases))
    print(json.dumps(report, ensure_ascii=False, indent=2))
    raise SystemExit(0 if report['passed'] else 1)


if __name__ == '__main__':
    main()
