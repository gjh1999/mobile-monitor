# A0 · Git 工作状态恢复隔离用例

本目录是工单 A0 的候选交付。它用可重复运行的夹具驱动 R51 现有的 `handoff.py`
`capture` / `restore` 命令行入口，证明普通仓库的 Git 工作状态可带到新目录。

## 覆盖范围

正常夹具：

- 源仓库 A 与只持有共同提交的种子仓库 B（`--seed`）。
- 较旧备份：共同基线的 `git archive` 快照，逐路径列出与源端的差异和采用来源。
- 未推送提交：A 在共同提交之后新增的提交。
- 同一文件 `note.txt` 的两层修改：索引中为 `index-version`，工作树为
  `worktree-version`，状态为 `MM`。
- 删除：受控文件 `remove.txt` 在工作树被删除，恢复后仍保持删除意图。
- 选入的未跟踪文件：`notes/a0-note.md` 通过 `--include` 明确选入，恢复后
  存在、哈希一致且仍为未跟踪文件。
- 反例：`notes/private.txt` 未选入、`ignored.log` 被忽略，均不得进入交接包。
- 封存包在项目外生成，恢复目录尚不存在；恢复后核对恢复回执与逐文件哈希。

未解决合并夹具：

- 独立仓库停在 `git merge` 冲突现场（存在 `MERGE_HEAD` 与未合并索引条目）。
- `capture` 必须以退出码 1 拒绝，且不生成封存包。
- 拒绝后源目录逐文件 SHA-256、冲突状态、`MERGE_HEAD` 和冲突标记保持不变。

线程记录仅作为 `capture` 的输入夹具（与 `tests/test_handoff.py` 相同的隔离
JSONL 结构）。A0 只验证 Git 层；真实原线程接续与目标机执行由 C0 验证。

## 运行

在任一目录执行（Python 3.10+，需要 Git）：

```powershell
py -3 refactor/tests/git-import/run_git_import.py
```

可选参数：

```powershell
py -3 refactor/tests/git-import/run_git_import.py --output 'D:\temp\a0-run' --evidence 'D:\temp\a0-evidence'
```

- `--output`：本次运行的完整夹具目录，默认为 `build/<时间戳>/`。每次运行新建，
  便于复跑对比；该目录被本目录的 `.gitignore` 排除，但保留在磁盘上供检查。
- `--evidence`：报告与运行记录目录，默认为本目录的 `evidence/`。默认会覆盖
  上一次的同类证据文件；需要保留前次结果时显式传入新目录。
- `--handoff`：`handoff.py` 路径，默认为本副本仓库根目录的 `handoff.py`。

退出码：`0` 全部通过，`1` 存在未通过核对项，`2` 执行错误。

## 产物

| 文件 | 内容 |
|---|---|
| `evidence/report.json` | 机器可读的完整运行记录、核对项、路径清单和命令输出 |
| `evidence/report.md` | 人类可读的运行记录与差异清单 |
| `evidence/diff-manifest.csv` | 逐路径的较旧备份、源端 HEAD/索引/工作树、采用来源、期望与实测 |
| `evidence/commands.txt` | 所有 Git 与 `handoff.py` 调用的命令、退出码和输出（仓库 `.gitignore` 排除 `*.log`，故用 `.txt`） |
| `build/<run-id>/` | 源仓库 A、种子仓库 B、较旧备份、封存包、恢复目录、合并夹具 |

## 核对项与工单验收的对应

| 工单要求 | 本用例的观测 |
|---|---|
| 分支与未推送历史 | `git branch --show-current`、`git rev-parse HEAD`、`git log --format=%H <共同提交>..HEAD` |
| 暂存区 | `git write-tree`、`git show :note.txt`、`git ls-files -v --stage` 的散列 |
| 工作树 | `note.txt` 字节 SHA-256、`git status --porcelain=v1`、`MM` 状态 |
| 删除与未跟踪文件 | 删除路径存在性与状态；选入文件存在、SHA-256 一致、`ls-files --others` 仍为未跟踪 |
| 较旧备份与采用来源 | `diff-manifest.csv` 的逐路径列 |
| 未解决合并阻止交还 | 独立夹具中 `capture` 退出码、拒绝原因、包不存在、源目录逐字节保留 |
| 负责人新目录复跑 | 上述唯一命令；每次运行生成新的完整夹具与证据 |

## 已知边界

- 未验证真实 Codex CLI 续接、第二台物理设备或真实网络传输；这些不属于 A0，
  真实接续由 C0 验证。
- R51 已列明不支持的状态不在本用例范围：Git LFS、子模块、稀疏检出、
  intent-to-add、特殊索引标志、在途 rebase/cherry-pick 等。
- 夹具中 Windows 大小写、Unicode 路径与超长路径未单独覆盖。
