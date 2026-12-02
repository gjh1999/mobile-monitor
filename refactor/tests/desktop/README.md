# C1/C2 桌面端固定样例与双客户端验收

本目录验证 `refactor/desktop/` 的同步状态、冲突视图和 P2 会话同步界面，并提供
参数化双客户端验收入口。固定样例与夹具模式只使用 B0 固定夹具、P2 会话内存替身、
隔离临时目录和测试线程数据；真实 CLI 模式使用独立 PostgreSQL、B0 Go 服务、
A0 `lanxi-sync` 和两个隔离 Git 项目，不访问真实项目或正式服务。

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

预期：固定样例检查 `27/27`（C1 文件同步 17 项 + C2 会话同步 10 项），双客户端夹具
验收 `10` 个场景、`121` 项断言全部通过（C1 文件 5 个场景 + C2 会话 5 个场景）；
真实 CLI 全栈 `13` 个场景、`277` 项断言全部通过；末行均包含 `ALL PASSED`，退出码 0。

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

## C2 会话同步固定样例（P2）

输入为 `fdb58bd2` 的 `refactor/docs/P2会话同步协议.md`。`conversation-checks.mjs`
由 `run_checks.mjs` 注册，覆盖固定样例：

| 类别 | 覆盖 |
|---|---|
| mirror | 线程序号从 1 连续、按序展示、同 `(thread_id, source_event_id)` 去重、同 ID 不同内容 409 |
| local-send | 气泡先于持久化立即显示；持久化失败保留输入且不调用适配器 |
| offline | 断线发送保持 pending，重连只投递一次，重复重连不重发 |
| unknown | 回执丢失保持 unknown，不自动重发；核对适配器回执后确认并合并 |
| restart | dispatching 在重启后恢复为 unknown，不自动重发 |
| history | 工具调用与工具结果只读；回放与重连不执行工具、不调用适配器 |
| deletion | 摘要哈希与目标线程已提交内容核对；错误摘要拒绝；墓碑先于活动线程；B 回执可查；重启不复活；重复删除幂等、改参数 409 |

会话双客户端场景并入 `run_dual_client_acceptance.mjs` 的夹具模式（与文件同步共用
`runScenario` 证据结构）：

| 场景 | 断言要点 |
|---|---|
| conversation-offline-send-immediate | 气泡先于持久化出现；离线不调用适配器；重启保留 pending；重连恰好投递一次；B 只显示一次 |
| conversation-reconnect-dedupe | 重复来源事件返回原序号；B 重复拉取与重连仍只显示一次；本机气泡与服务端回显按 item_id 合并 |
| conversation-history-read-only | 历史工具/结果 `readOnly=true`、`executesTool=false`；回放与重连适配器调用 0 次 |
| conversation-unknown-outcome | 回执丢失不自动重发；核对后确认；服务端仅一条事件 |
| conversation-offline-deletion | A 摘要转入 t2 后删除 t1；B 重连先应用墓碑再恢复 t2；待传项清理；B 回执可查；重启后 t1 不复活 |

`conversationFixture.ts` 只是固定样例内存替身，不是 B2 Go/PostgreSQL 服务的实现；
`ConversationClient` 是界面与验收共用的状态模型，不是 A2 Rust outbox 的替代实现。
真实接入边界为 `src/sync/conversation.ts` 中的 `ConversationTransport`（事件、删除、
回执查询）与 `ConversationAdapter`（来源 Codex 发送与回执核对）。真实 A2/B2
组件交付后，应在相同协议场景下替换固定替身复跑，并保留现有固定样例回归。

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
| GET | `/state` | 设备、工作区、项目目录、阶段、游标、调度、冲突、租约 |
| POST | `/file` | `{path, content_base64}` 写入本机文件并登记同步任务 |
| GET | `/file?path=` | 返回本机文件内容、SHA-256 与大小；不存在返回 404 |
| POST | `/delete` | `{path}` 删除本机文件，供远端删除冲突用例使用 |
| POST | `/sync` | 执行一轮拉取/调度；返回应用数、冲突数、游标、阶段、`elapsed_ms` |
| POST | `/disconnect` / `/reconnect` | 模拟断线与重连；重连应补拉事件 |
| POST | `/schedule` | `{policy}` 切换四档策略，返回真实 CLI 的 `next_due_at` |
| POST | `/enter` | `{delay_ms}` 记录进入项目时间；on-enter 策略下等待后同步 |
| POST | `/manual-merge` | 执行真实 `merge`，绕过计时但仍校验分支与写入租约 |
| GET | `/conflicts` | 列出真实 CLI 的未解决冲突 |
| POST | `/lease/acquire` / `renew` / `release` / `status` | 独立租约操作与视图 |
| POST | `/resolve` | `{conflict_id, action, merged_text_base64?}` 解决冲突后执行真实 sync |

代理管线自测（本地假代理，不代表真实联调）：

```powershell
node refactor/tests/desktop/run_dual_client_acceptance.mjs --selftest-agents
```

预期 `5` 个场景、`17` 项断言全部通过，模式为 `agents-selftest`。

当前 A1/B1 未交付，真实 `--agent-a/--agent-b` 模式尚未实跑，单列待验。B1 服务端语义以
`refactor/docs/protocol-draft/` 为准；夹具协调器与本地假代理只是测试替身，不是服务端或
A1 客户端实现。

## 真实 lanxi-sync CLI 模式（P1 验收续单）

`lanxi_sync_agent.mjs` 是回环验收代理：它启动本地 HTTP 服务实现 `AgentClient`
契约，并启动一个透明 TCP 转发层指向真实 Go 服务。所有状态字段来自真实
`lanxi-sync status/sync/config/enter/lease/conflict --json`；代理不保存、不注入、
不伪造同步状态。`/disconnect` 直接销毁新连接，CLI 观察到真实连接重置；
`/reconnect` 恢复转发后执行一次真实同步。真实 CLI 模式只读取 `fixtures.json`
的测试文本与期望 SHA-256 作为写入内容；不使用 `FixtureCoordinator`、`fake-agent`
或任何夹具同步状态。

| 代理接口 | 真实动作 |
|---|---|
| GET `/state` | `lanxi-sync status --json`（含 `schedule`/`lease` 字段） |
| POST `/file`、GET `/file`、POST `/delete` | 在独立 Git 项目内写入/读取/删除文件；不触发同步 |
| POST `/sync` | `lanxi-sync sync --json`，返回退出码、报告与状态 |
| POST `/disconnect` / `/reconnect` | 切断/恢复透明转发；重连后再执行一次 sync |
| POST `/schedule` | `lanxi-sync config --policy <policy> --json` |
| POST `/enter` | `lanxi-sync enter --delay-ms <ms> --json`；on-enter 策略下由 CLI 等待后同步 |
| POST `/manual-merge` | `lanxi-sync merge --json`，仍校验登记分支与写租约 |
| GET `/conflicts` | `lanxi-sync conflict list --json` |
| POST `/lease/acquire` / `renew` / `release` / `status` | 对应 `lanxi-sync lease <action> --json` |
| POST `/resolve` | `lanxi-sync conflict resolve --conflict-id <id> --action <action> [--file <merged>] --json`，随后执行真实 sync |

结果中的 `pending_upstream_interfaces` 预期为空；四档调度、进入后同步、独立租约
与冲突解决均由真实 CLI 命令支撑。`sync --scheduled` 才按 `next_due_at` 跳过，
`merge` 手动合流不因 12h/24h 计时被跳过，但仍受分支与写租约约束。

真实 CLI 模式场景（`run_dual_client_acceptance.mjs --lanxi-sync ...`）：

| 场景 | 断言要点 |
|---|---|
| real-cli-preflight | 两设备/项目/Git 分支独立；SQLite 状态存在；真实服务 `/healthz`；能力清单全部受支持；两端基线同步 |
| real-cli-save-a-to-b | A 写入 `p` 并真实 sync 上传；B 真实 sync 拉取；文件哈希与游标；记录端到端耗时 |
| real-cli-disconnect-reconnect | B 断开后 A 提交 v9；B 离线同步退出码 3 且游标不动；重连补拉 v9；记录耗时 |
| real-cli-conflict-both-sides | B 离线改 `p`、A 提交 v10；B 重连后服务端 409，双方副本与哈希留存；主路径不被静默覆盖 |
| real-cli-manual-merge-sync | 真实 `merge` 上传 `q`；A 拉取；报告 `manual=true` |
| real-cli-interfaces-supported | 能力清单无缺口；`lease status` 与 `conflict list` 由真实 CLI 返回 |
| real-cli-server-state | 直接读取真实 `manifest`/`events`：`p` v3、`q` v1、事件 1–4；两端 ACK 4 与 SQLite 哈希 |
| real-cli-conflict-keep-local | `conflict list` 取真实冲突；keep-local 后以最新远端基线重新上传；A/B 字节一致；双方副本未变 |
| real-cli-conflict-keep-remote | 新冲突 keep-remote 后主路径与 A 均为远端字节；本机副本仍保留 |
| real-cli-conflict-merge | `--file` 提交合并结果；A/B 均为合并字节；双方原始副本留存 |
| real-cli-conflict-accept-delete | 远端删除冲突 accept-delete 后 A/B 主路径均删除；本机副本与删除标记留存 |
| real-cli-four-tier-scheduling-and-manual-merge | high 立即；12h/24h `--scheduled` 跳过且不推进游标；manual merge 上传待传；on-enter 约 3 秒后同步；分支不符与 lease_held 均阻止手动合流 |
| real-cli-lease-lifecycle-and-fencing | acquire/renew、第二设备 lease_held、到期后新代次取得、旧写入方 renew 被 `lease_fenced` 拒绝、release |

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
- 真实 CLI 模式按 A0 副本当前 `refactor/desktop/src-tauri/src/sync/` 源码快照构建
  `lanxi-sync.exe`（源码清单、二进制 SHA-256 与构建日志记录在证据中）。A0 定版后
  需用其最终 CLI 参数复跑；若 CLI 参数变化，本目录按新参数调整。
- 租约 TTL 由 A0 CLI 固定为 30 秒；lease-lifecycle 场景实际等待约 32 秒以取得新
  fencing token，测试总耗时因此较长。
- 同一路径在重连时可能同时产生“上传被拒”和“事件应用分叉”两条冲突记录；验收逐条
  用真实 `conflict resolve` 解决后再检查主路径与双方副本。
- 真实服务来自 B0 副本当前 `refactor/server/` 工作树快照（HEAD 与逐文件 SHA-256
  记录在 `stack/stack.json`、`stack/server-source-sha256.txt`）。B0 的 cleanup/serve
  跨进程互斥退修不影响本用例的同步路径，但仍属上游待闭合事项。
- 四档调度、独立租约与冲突解决已通过真实 CLI 与真实 Go/PostgreSQL 验证；A0/B0
  封存最终版本、真实跨设备网络、TLS 与 R51 回切仍待阶段联调，不由本目录的夹具或
  回环结果代替。
- C2 会话验收只使用内存协调服务与适配器替身，未连接真实 A2 Rust outbox、B2 Go
  会话 API、PostgreSQL 或 Codex 实例。固定样例证明前端状态模型与协议行为；
  真实断网、重启、删除与原生线程结果仍须在 A2/B2 就绪后复跑并记录。
- 会话事件 `content` 在固定样例中是已裁剪的展示文本。真实适配器必须在写入前
  剔除原始事件、环境值、令牌与完整命令输出；本目录的替身不能代替该隐私检查。
## R51 原版桌面对照

正式桌面入口使用原有 Qt 工作台。以 R51 标签源码和重构分支分别运行 `tests/smoke_desktop.py --project-directory <共用项目目录> --output <证据目录>`。两次使用同一台 Windows、Python 和 PySide6 环境。截图应比较解码后的像素，并记录采样时的焦点、鼠标交互状态和动态时间。

2026-12-02 对照运行中，两端均通过原生 Qt 交互回归，覆盖双客户端控制、即时气泡、草稿、重命名、审批、菜单和托盘。28 个同名截图尺寸一致，20 张像素一致。其余 8 张逐图定位到便笺时间、导航按钮渲染和项目列表背景高亮。正式桌面源码、Web 资源和应用图标与 R51 标签一致。此轮证据覆盖源码层的原版界面回归，打包升级及实际接入重构服务后的界面验收另行复跑。

## C3 P3 R51 交接界面固定状态验收

输入为 `73bf8f0d` 的 `refactor/docs/P3项目交接协议.md`；固定状态由
[p3-fixtures.json](p3-fixtures.json)（`C3-P3-F0-v1`）给出：同一项目两个受管线程、
一个已登记的 VS Code 占用，以及来源端审批请求。本目录只增加测试入口和证据，不修改
R51 Qt 组件。

复验命令（任选其一，Python 需可导入 PySide6）：

```powershell
# 一次运行完整 R51 smoke 并核对 C3 矩阵、场景和截图
node refactor/tests/desktop/run_p3_desktop_acceptance.mjs --python <python.exe>

# 直接运行桌面 smoke；同时写出 p3-result.json 与 p3-*.png
<python.exe> tests/smoke_desktop.py --output <证据目录>
```

预期：`47/47` 项组件/方面检查通过，`9` 个场景（其中 7 个为工单要求场景），
`8` 张截图，末行 `ALL PASSED`，退出码 0。证据目录包含 `result.json`、
`summary.txt`、`hashes.json`、`p3-result.json` 及 `p3-*.png`。

| 组件 | 材质 | 交互 | 动效 | 功能 |
|---|---|---|---|---|
| `main_window` | 毛玻璃卡片、窗口图标 | 任务切换、恢复后重新启用控件 | 标题栏 160 ms OutCubic | 两任务、映射目录、历史只读 |
| `tray` | 托盘图标与原生菜单 | 关闭隐藏、重新打开、隐藏时弹审批 | 无自定义动效；文本同步更新 | 交还中/等待 2 个任务/已交还，控制权守卫 |
| `blocking_prompt` | 位于毛玻璃对话卡内的静音标签 | 阻塞时禁用交还与发送 | 无自定义动效；刷新即时更新 | IDE 占用、任务占用、清除后恢复 |
| `approval_dialog` | 队列/详情双毛玻璃面板 | 勾选、同意、拒绝、关闭 | 无自定义动效；打开即时可见 | 接受一次、拒绝、回到 Codex、重连去重 |

场景与断言：

- `ide_blocking`：项目被来源设备 IDE 占用时显示关闭 IDE 的提示，交还与启卷禁用。
- `two_task_wait`：同一项目两个线程均被列出；来源设备持有项目或线程时显示具体占用。
- `accept_once`：目标端只排队，来源端恰好执行一次；重放不再次执行，弹窗不重现。
- `reject`：拒绝恰好产生一次来源端 `decline`，重放不重复。
- `back_to_codex`：关闭澜汐弹窗并在来源 Codex 处理；目标端不提交决定，请求随来源
  状态消失；本机 Hook 提醒显示「请在发起请求的 Codex 窗口确认」。
- `reconnect_dedupe`：重连后待审批仍可查看但不重复弹窗；一次决定只执行一次。
- `original_thread_recovery`：恢复的原线程 ID 不变，历史与已完成工具记录只读展示，
  刷新不重复、不重放旧工具；启卷使用映射目录。

未验证项：真实 A3/B3 服务、真实 Codex 原生连接与 B 在映射目录执行新一轮、真实
断网/重连、来源端审批执行和完整回滚；这些由负责人在 P3 联验中复跑。固定状态只证明
R51 界面和前端状态行为，不代替 A3/B3 的服务端语义或原生适配器。
