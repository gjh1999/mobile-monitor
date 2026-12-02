# C1 桌面端固定样例与双客户端验收

本目录验证 `refactor/desktop/` 的同步状态与冲突视图，并提供参数化双客户端验收入口。
所有用例只使用 B0 固定夹具、隔离临时目录和测试线程数据，不访问真实项目或正式服务。

## 复验命令

```powershell
# 在 refactor/desktop 下
npm ci
npm run build
npm test

# 或分别运行（需先 npm run build:lib）
node ../tests/desktop/run_checks.mjs
node ../tests/desktop/run_dual_client_acceptance.mjs
```

预期：固定样例检查 `17/17`，双客户端夹具验收 `5` 个场景、`55` 项断言全部通过，
最后一行包含 `ALL PASSED`。退出码 0。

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

## 范围限制

- 夹具双端引擎覆盖 B0 样例使用的 `file.created` / `file.updated` / `file.deleted`。
  共享输入新增的重命名 `from_new_version` 源路径墓碑由 A1 实现，真实双端联调时补验。
- `event_id` 按不透明字符串处理，连续性与去重只看 `(stream, seq)`。
- 对象上传长度由 HTTP 运行时按字节设置，服务端与夹具均以真实字节的 SHA-256 复核。
