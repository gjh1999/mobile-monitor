# C0 · 原线程跨目录接续验证

本目录是 C0 工单的候选交付。用例复用 R51 的 `handoff.py`
（`capture` / `restore` / `prepare_resume`）和原生 Codex CLI，在两个
隔离的 `CODEX_HOME`、两个不同绝对路径之间完成一次原线程接续：

- 设备 A（`identity=office`）在项目 A 的专用线程执行一轮，经原生 shell
  工具在**当前目录**的 `marker.txt` 追加 `A-marker` 并输出实际
  `CWD=...`，退出 CLI 后封存。
- 设备 B（`identity=laptop`）从 seed 恢复到不同绝对目录，按
  `prepare_resume` 装入**同一线程 ID**，再用
  `codex exec resume <线程 ID>` 执行新一轮，在当前目录追加 `B-marker`。

## 最短复验命令

默认使用仅监听 `127.0.0.1` 的回环 Responses 夹具，可离线、可重复：

```powershell
py -3.10 .\refactor\tests\thread-resume\run_c0_thread_resume.py `
  --work .local-evidence\work-复核-时间戳
```

使用本机已登录 ChatGPT 账户（复制 `auth.json` 到两个隔离 `CODEX_HOME`，
不修改原凭据）：

```powershell
py -3.10 .\refactor\tests\thread-resume\run_c0_thread_resume.py `
  --real-login --model gpt-6.2-astra `
  --work .local-evidence\work-真实复核-时间戳
```

脚本会在 `refactor\tests\thread-resume\evidence\<UTC 时间>-<随机后缀>\`
写出 `result.json`、前后会话 JSONL、两个 CLI 的 stdout/stderr、封存/恢复
回执、marker 前后内容、`tool-executions.json` 和 `sha256sums.txt`。
真实登录模式的全量会话日志保留在 `--evidence` 指定的本机目录；本仓库只
提交不含 `creator_account_id` / `creator_user_id` 的摘要与工具证据。

要求：Windows、Python 3.10+、Git、PATH 中可执行的原生 `codex`
（已实测 `codex-cli 0.172.0`）。`--real-login` 还要求 `--auth`
（默认 `%USERPROFILE%\.codex\auth.json`）存在且有效。

## 凭据生命周期

`--real-login` 只把源 `auth.json` 复制到两个隔离 `CODEX_HOME`，不修改源文件。
复制入口 `install_credentials()` 在写入前登记目标；主流程从第一份复制之前
进入外层 `try`，`finally` 只删除本次登记的副本。目标已存在时拒绝覆盖，
避免误删或改写既有凭据。

用假凭据覆盖四条退出路径（不调用真实模型）：

```powershell
py -3.10 .\refactor\tests\thread-resume\check_credential_cleanup.py
```

- 正常结束；
- 第一份复制抛错；
- 第一份复制成功、第二份目标被占用；
- 两份复制完成后初始化异常。

四条路径均验证隔离目录无 `auth.json` 残留、源文件内容不变。实际主流程
另用假凭据和假 codex 验证：A 轮在复制后失败时两个 `CODEX_HOME` 均无残留。
证据见 `evidence/credential-cleanup-20261202/`。

## 断言与证据映射

| 验收要求 | 断言/证据 |
|---|---|
| B 继续**原线程** | B 轮 `thread.started` 与 A 相同；`result.json.thread`、两段 CLI stdout |
| 历史仍含 A 的已完成轮次 | `b-session-before-b.jsonl` 与 `a-session.jsonl` 逐字节相同（SHA-256 一致）；A 的 `task_complete` 在 B 会话中 |
| B 在**不同目录**实际执行 | 工具调用使用相对 `marker.txt` 并在输出中报告 `CWD=...`；`result.json.execution_paths.A/B` 分别断言实际输出目录与项目目录一致 |
| 会话元数据指向 B | 最后一轮 `turn_context.cwd` 为 B 项目目录；`result.json.devices.B.cwd` |
| 有可核对的新轮次结果 | B 轮 `turn.completed`、`B-done` 回复；`b-marker-after-b.txt` |
| 预期只有一行 A 和一行 B | B 项目 `marker.txt` 为 `A-marker`、`B-marker`；`result.json.marker` |
| 旧工具调用没有重放 | A 的调用仅 1 次；B 轮后 B 端 marker 中 `A-marker` 仅 1 行；A 端 marker 的内容与 SHA-256 在 B 结束后保持不变 |
| 记录版本、线程、轮次、路径映射 | `result.json.environment`、`devices`、`turns`、`paths`、`commands.txt` |

脚本同时核对封存/恢复后的 Git HEAD 与 `git status --porcelain`，作为
原线程接续的附带一致性证据。

## 本轮实测（2026-12-02，退修后）

- Codex CLI：`codex-cli 0.172.0`；Git 2.45.1；Python 3.10.11；Windows 10.0.26100。
- 回环夹具第 1 次：线程 `01a235c0-d591-7531-a0dc-bd5afc7ef3e6`；
  A 轮 `01a235c0-d8dc-7bf0-8746-8bbb92cc05fa`；
  B 轮 `01a235c0-f16e-7d22-bd93-36725acfbec0`；
  证据 `evidence/20261202T075558Z-14905e/`；13/13 断言通过。
- 回环夹具第 2 次：线程 `01a235c1-15fe-78c1-b425-a4bce6590712`；
  A 轮 `01a235c1-1727-7220-83a4-b23018f98f2b`；
  B 轮 `01a235c1-45fe-7093-8c67-5e491ccfbb40`；
  证据 `evidence/20261202T075613Z-9113e7/`；13/13 断言通过。
- 真实 ChatGPT 登录：模型 `gpt-6.2-astra`；线程
  `01a235bb-f2e0-7882-a75a-39e8426b340a`；A 轮
  `01a235bb-f866-7b62-9c90-f4544aa84e02`；B 轮
  `01a235be-2a63-7082-9a73-daeee2528355`；12/12 断言通过。
  摘要与工具证据 `evidence/real-login-20261202T075038Z-a2e046/`；
  全量真实会话日志保留在本机 `.local-evidence/real-login-evidence-2/`。
- 凭据生命周期修改后的回环回归：线程
  `01a235fa-cc60-7021-87c8-4bdca926f733`；A 轮
  `01a235fa-ccc1-7350-bc3f-35b14e0e72dd`；B 轮
  `01a235fa-d83d-7e92-96c0-f49a99d310e4`；
  证据 `evidence/20261202T085917Z-252df0/`；13/13 断言通过。
- 四次运行的共同结果：A 的调用只执行 1 次；A 与 B 的工具输出分别报告
  各自项目目录；B 恢复后的历史前缀逐字节一致；marker 最终为
  `A-marker`、`B-marker`。

## 未验证项

- 第二台物理 Windows 设备及独立第二登录账号（真实登录轮次为同一账户的
  两个隔离 `CODEX_HOME`）。
- Codex CLI `0.169.1`；本机实测 `0.172.0`。`handoff.advance_session`
  （回程快进）仍只校验 `0.169.1`，本用例是 A→B 单向恢复，不经过该分支。

## 说明

- 原生 CLI 以 `danger-full-access` 在一次性隔离目录中执行，便于工具
  调用写入 marker；不要把该参数用于真实项目。
- 用例只操作 `--work` 指定目录内的临时仓库和两个独立 `CODEX_HOME`，
  不读取或写入正式工作区、主仓或其他工单副本。
- `--real-login` 仅把本机 `auth.json` 复制到隔离目录；凭据不写入证据、
  不提交、不跨机传输。
