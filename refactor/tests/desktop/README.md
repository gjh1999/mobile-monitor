# C1 桌面端固定样例与双客户端验收

本目录验证 `refactor/desktop/` 的同步状态与冲突视图，并提供参数化双客户端验收入口。
固定样例与夹具模式只使用 B0 固定夹具、隔离临时目录和测试线程数据；真实 CLI 模式
使用独立 PostgreSQL、B0 Go 服务、A0 `lanxi-sync` 和两个隔离 Git 项目，不访问真实
项目或正式服务。

## 复验命令

```powershell
# 在 refactor/desktop 下
npm ci
npm run build
npm test

# 或分别运行（需先 npm run build:lib）
node ../tests/desktop/run_checks.mjs
node ../tests/desktop/run_dual_client_acceptance.mjs

# 真实 CLI 全栈（隔离 PostgreSQL + B0 Go 服务 + A0 lanxi-sync）
node ../tests/desktop/run_real_cli_stack.mjs `
  --lanxi-sync <A0>/refactor/desktop/src-tauri/src/sync/target/debug/lanxi-sync.exe `
  --server-src <B0>/refactor/server `
  --go-bin <B0>/refactor/参测工作区-deepseek/_toolchain/go/bin/go.exe `
  --pg-bin <隔离运行目录>/pg/pgroot2/bin
```

预期：固定样例检查 `17/17`，双客户端夹具验收 `5` 个场景、`55` 项断言全部通过；
真实 CLI 全栈 `7` 个场景、`103` 项断言全部通过；末行均包含 `ALL PASSED`，退出码 0。

## 固定样例检查（run_checks.mjs）

| 类别 | 覆盖 |
|---|---|
| fixtures | 重算 B0 夹具全部内容字节的 SHA-256 与大小 |
| protocol | 按 3.2 规范化规则重算 11 个操作的请求摘要，含 `op-1` 规范串 |
| samples | 等待（调度/写入权）、写盘失败、冲突双方、远端删除冲突、应用记录恢复、快照对账中/已完成 |
| schedule | 高优先级、每 12 小时、每 24 小时、进入后同步、手动合流、分支阻止、离线 |
| recovery | 应用记录的目标/原基线/第三种内容/删除四类恢复；G6 快照 42 → 事件 43 |
| conflict | 保留本机、采用远端、合并、接受删除、冲突副本排除、远端再变化重开 |
| state | 阶段优先级与 ACK 禁止边界 |

## 双客户端验收（run_dual_client_acceptance.mjs）

默认夹具模式在同一进程内启动两个 `ClientSession` 和一个内存协调服务（测试替身），
覆盖：

| 场景 | 断言要点 |
|---|---|
| save-a-to-b | A 保存 `p`（v8）→ B 拉取应用；哈希、游标 41、请求摘要与回执一致；记录端到端耗时 |
| disconnect-and-reconnect | B 离线时 A 保存 v9；B 离线拉取不动游标；重连后应用 v9 并记录耗时 |
| conflict-both-sides-and-resolution | B 离线改 `p`，A 保存 v10；B 重连保留本机 `stale` 与远端 v10 双方内容；取得租约后保留本机，以 v10 为基线提交，A 收到结果 |
| four-tier-scheduling | 四档策略的到期时间、手动合流优先、分支检查阻止手动合流 |
| manual-merge-flush | 24 小时策略下待传不提前上传；手动合流强制调度并记录耗时 |

耗时字段在夹具模式中是进程内数值，只用于回归比较；架构 4.1 的 1～2 秒网络目标需在真实
A/B 联调中记录，不能以本模式数值代替。

每次运行写出：

- `evidence/dual-<时间戳>-<随机>/result.json`：场景、断言、哈希、耗时、环境。
- `evidence/dual-.../timeline.jsonl`、`summary.txt`、`hashes.json`。
- 完整日志同时写入外层 `.local-evidence/c1-dual-<时间戳>-<随机>/timeline.jsonl`。

## 真实 A/B 参数化入口

A1（Rust 本机核心）就绪后，在回环地址提供下列 JSON 代理接口，然后执行：

```powershell
node refactor/tests/desktop/run_dual_client_acceptance.mjs `
  --agent-a http://127.0.0.1:7801 `
  --agent-b http://127.0.0.1:7802 `
  --workspace workspace_W --branch main
```

| 方法 | 路径 | 语义 |
|---|---|---|
| GET | `/state` | 设备、工作区、项目目录、阶段、游标、头部、冲突、租约 |
| POST | `/file` | `{path, content_base64}` 写入本机文件并登记同步任务 |
| GET | `/file?path=` | 返回本机文件内容、SHA-256 与大小；不存在返回 404 |
| POST | `/sync` | 执行一轮拉取/调度；返回应用数、冲突数、游标、阶段、`elapsed_ms` |
| POST | `/disconnect` / `/reconnect` | 模拟断线与重连；重连应补拉事件 |
| POST | `/schedule` | `{policy}` 切换四档策略 |
| POST | `/enter` | 记录进入项目时间，约 5 秒后后台同步 |
| POST | `/manual-merge` | 手动合流，绕过计时但仍校验分支与写入权 |
| POST | `/lease/acquire` | 取得写权 |
| POST | `/resolve` | `{conflict_id, action, merged_text_base64?}` 解决冲突 |

代理管线自测（本地假代理，不代表真实联调）：

```powershell
node refactor/tests/desktop/run_dual_client_acceptance.mjs --selftest-agents
```

预期 `5` 个场景、`17` 项断言全部通过，模式为 `agents-selftest`。

当前 A1/B1 未交付，真实 `--agent-a/--agent-b` 模式尚未实跑，单列待验。B1 服务端语义以
`refactor/docs/protocol-draft/` 为准；夹具协调器与本地假代理只是测试替身，不是服务端或
A1 客户端实现。

## 真实 lanxi-sync CLI 模式（P1 联调续单）

`lanxi_sync_agent.mjs` 是回环验收代理：它启动本地 HTTP 服务实现 `AgentClient`
契约，并启动一个透明 TCP 转发层指向真实 Go 服务。所有 `/state` 与 `/sync` 字段
来自真实 `lanxi-sync status/sync --json`；代理不保存、不注入、不伪造同步状态。
`/disconnect` 直接销毁新连接，CLI 观察到真实连接重置；`/reconnect` 恢复转发后
执行一次真实同步。真实 CLI 模式只读取 `fixtures.json` 的测试文本与期望 SHA-256
作为写入内容；不使用 `FixtureCoordinator`、`fake-agent` 或任何夹具同步状态。

| 代理接口 | 真实动作 |
|---|---|
| GET `/state` | `lanxi-sync status --json` |
| POST `/file`、GET `/file` | 在独立 Git 项目内写入/读取文件；不触发同步 |
| POST `/sync` | `lanxi-sync sync --json`，返回退出码、报告与状态 |
| POST `/disconnect` / `/reconnect` | 切断/恢复透明转发；重连后再执行一次 sync |
| POST `/manual-merge` | 执行一次真实 sync；CLI 无调度策略，手动合流等价于手动同步 |

以下接口 CLI 尚无命令，代理返回 501 并给出最小上游请求，结果中单列待验：

- `POST /schedule`：四档策略、`next_due_at` 与按策略决定是否上传。
- `POST /enter`：进入项目事件或进入后延迟同步。
- `POST /lease/acquire`：独立租约获取/续租/释放与租约视图。
- `POST /resolve`：冲突列出与解决（keep-local/keep-remote/merge/accept-delete）。

真实 CLI 模式场景（`run_dual_client_acceptance.mjs --lanxi-sync ...`）：

| 场景 | 断言要点 |
|---|---|
| real-cli-preflight | 两设备/项目/Git 分支独立；SQLite 状态存在；真实服务 `/healthz`；能力缺口清单；两端基线同步 |
| real-cli-save-a-to-b | A 写入 `p` 并真实 sync 上传；B 真实 sync 拉取；文件哈希与游标；记录端到端耗时 |
| real-cli-disconnect-reconnect | B 断开后 A 提交 v9；B 离线同步退出码 3 且游标不动；重连补拉 v9；记录耗时 |
| real-cli-conflict-both-sides | B 离线改 `p`、A 提交 v10；B 重连后服务端 409，双方副本与哈希留存；主路径不被静默覆盖 |
| real-cli-manual-merge-sync | 真实 sync 上传 `q`；A 拉取；标注调度能力缺口 |
| real-cli-upstream-interface-gaps | 四个缺失接口均返回 501 与最小上游请求 |
| real-cli-server-state | 直接读取真实 `manifest`/`events`：`p` v3、`q` v1、事件 1–4；两端 ACK 4 与 SQLite 哈希 |

直接对已启动的真实服务运行：

```powershell
node refactor/tests/desktop/run_dual_client_acceptance.mjs `
  --lanxi-sync <lanxi-sync.exe> --server-url http://127.0.0.1:<port> `
  --workspace workspace_C1 --branch main `
  --device-a device_C1A --device-b device_C1B `
  --token-a token-C1A --token-b token-C1B `
  --work <完整日志目录> --evidence <交付证据目录>
```

`run_real_cli_stack.mjs` 负责构建并启动全栈（必要时 `npm ci` 与 `build:lib`、
源码快照、Go 构建、`initdb`、迁移、建工作区/设备、`serve`、验收、服务端最终
状态、进程清理）。证据目录包含：

- `dual/result.json`、`summary.txt`、`hashes.json`、`timeline.jsonl`。
- `dual/real-cli-device_*-cli-calls.jsonl`：每次真实 CLI 的完整 stdout/stderr 与退出码。
- `dual/real-cli-device_*-proxy-requests.jsonl`：代理转发的真实 HTTP 请求与状态码。
- `dual/real-cli-server-snapshot.json`、`real-cli-capabilities.json`。
- `stack/stack.json`、`server-source-sha256.txt`、`server.log`、`postgres.log`、
  `server-final-state.json`、`desktop-build.log`、构建/迁移/管理命令日志。

## 范围限制

- 夹具双端引擎覆盖 B0 样例使用的 `file.created` / `file.updated` / `file.deleted`。
  共享输入新增的重命名 `from_new_version` 源路径墓碑由 A1 实现，真实双端联调时补验。
- `event_id` 按不透明字符串处理，连续性与去重只看 `(stream, seq)`。
- 对象上传长度由 HTTP 运行时按字节设置，服务端与夹具均以真实字节的 SHA-256 复核。
- 真实 CLI 模式使用 A0 副本已构建的 `lanxi-sync.exe`（SHA-256 记录在结果与清单中）。
  A0 正在按联调补充约定更新源码与清单；本轮未在该副本内重新构建 Rust 二进制。
- 真实服务来自 B0 副本当前 `refactor/server/` 工作树快照（HEAD 与逐文件 SHA-256
  记录在 `stack/stack.json`、`stack/server-source-sha256.txt`）。B0 的 cleanup/serve
  跨进程互斥退修不影响本用例的同步路径，但仍属上游待闭合事项。
- 服务与 CLI 都在回环地址、明文 HTTP 上运行；真实跨设备网络时延、TLS、R51 回切
  仍待阶段联调，不由本目录的夹具或回环结果代替。
