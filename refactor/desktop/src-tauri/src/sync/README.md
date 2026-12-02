# A1/A2 · Rust 本机文件与会话同步核心（P1/P2 隔离候选）

本包位于 `refactor/desktop/src-tauri/src/sync/`，实现澜汐 P1 文件同步与 P2
会话同步的本机核心：

- **P1**：本地扫描、分支核对、SQLite 待传队列与应用记录、连续游标、断线重试、
  冲突双方留存、协议快照对账，以及供桌面黑盒驱动的命令。
- **P2**：会话 SQLite 发件箱、来源适配器状态机、会话事件连续游标投影、墓碑
  应用与删除 ACK、摘要校验与删除请求，以及可查询状态。

P1 协议输入为 B0 冻结草案 `refactor/docs/protocol-draft/`（`lanxi.v0-draft.1`）；
P2 输入为 `fdb58bd2` 的 [P2 会话同步协议](../../../../docs/P2会话同步协议.md)。
本包不修改协议、公共接口或 `src-tauri` 其他目录。真实 Codex 原生适配器、
真实线程验收与最终合入由项目负责人负责；本包提供 `ConversationAdapter` 边界
和黑盒命令，自测使用可编排的假适配器与样例服务。

## 构建与自测

```powershell
cd refactor/desktop/src-tauri/src/sync
cargo test
```

- Rust 1.75+；本包**零第三方依赖**，`cargo test` 不需要访问 crates.io。
- Windows 通过系统 `winsqlite3.dll` 访问 SQLite（找不到时依次尝试
  `sqlite3.dll`、`LANXI_SQLITE3_DLL`）。Unix 通过 `dlopen` 加载 `libsqlite3`。
- 测试夹具与二进制都在 `target/` 下生成，已被 `.gitignore` 排除。
- 预期：54 项测试全部通过（23 项单元测试 + 12 项 P2 会话测试 +
  19 项 P1 端到端/黑盒测试）。

## 桌面黑盒命令

```powershell
# 初始化项目状态（写入 <项目>/.lanxi-sync/config.json）
lanxi-sync init --project-dir <项目目录> --device-id device_B ^
  --server-url http://127.0.0.1:18080 --workspace-id workspace_W

# 查询本机状态（文件哈希、基线、待传、冲突、游标、ACK、调度、租约）
lanxi-sync status --project-dir <项目目录> --json

# 四档调度：high | 12h | 24h | on-enter；到期时间持久化在 SQLite
lanxi-sync config --project-dir <项目目录> --policy 12h --json
lanxi-sync sync --project-dir <项目目录> --scheduled --json  # 未到期返回 skipped
lanxi-sync sync --project-dir <项目目录> --json              # 立即同步（兼容旧入口）
lanxi-sync merge --project-dir <项目目录> --json             # 手动合流，立即同步并校验分支/写入权

# 进入项目：on-enter 策略约 5 秒后同步；--no-sync 只记录到期时间
lanxi-sync enter --project-dir <项目目录> [--delay-ms 5000] [--no-sync] --json

# 独立租约操作
lanxi-sync lease acquire|renew|release|status --project-dir <项目目录> --json

# 冲突列表与解决；解决后运行 sync 以最新远端基线重新提交
lanxi-sync conflict list --project-dir <项目目录> --json
lanxi-sync conflict resolve --project-dir <项目目录> --conflict-id <id> \
  --action keep-local|keep-remote|merge|accept-delete [--file <合并结果>] --json
```

- `init` 必须提供 `--device-id`、`--server-url`；`--workspace-id` 缺省为
  `workspace_<目录名>`，对接 B1 时请显式传入。
- `status`/`sync` 优先使用命令行参数，缺省读取 `.lanxi-sync/config.json`。
- 退出码：`0` 完成；`2` 因分支/租约暂停；`3` 完成但有错误；`1` 致命错误。
- `--json` 输出一次同步报告与同步后的完整状态；黑盒用例应只读取 stdout。

### 会话命令（P2）

```powershell
# 查询线程、投影计数、发件箱、墓碑、删除请求
lanxi-sync conversation status --project-dir <项目目录> --json

# 查询线程消息；尚未进入服务端投影的本机消息带 local=true 与当前状态
lanxi-sync conversation messages --project-dir <项目目录> --thread-id t1 --json

# 持久化并发起一条本机消息；--adapter-result 模拟来源适配器结果
lanxi-sync conversation send --project-dir <项目目录> --thread-id t1 \
  --item-id m1 --turn-id turn-1 --content "hello" \
  --adapter-result delivered|not-delivered|unknown|crash --json

# 墓碑优先同步：先应用删除标记并 ACK，再拉取活动线程事件，最后重试镜像
lanxi-sync conversation sync --project-dir <项目目录> --json

# 核对 unknown 发件项：只有适配器确认未投递才回到 pending
lanxi-sync conversation reconcile --project-dir <项目目录> \
  --thread-id t1 --source-event-id m1 \
  --adapter-result delivered|not-delivered|unknown --json

# 先保存并校验 Markdown 摘要，再核对目标摘要已转入，然后请求删除
lanxi-sync conversation delete --project-dir <项目目录> --thread-id t1 \
  --deletion-id d1 --summary-file summary.md \
  --target-thread-id t2 --target-item-id s1 [--sync] --json
```

`--adapter-result crash` 模拟进程在来源适配器调用过程中退出；下一条命令打开
引擎时会把 `dispatching` 恢复为 `unknown`。CLI 使用无原生副作用的
`NoopAdapter`/模拟适配器；真实 Codex 适配器接入 `ConversationAdapter` trait。

样例服务新增 P2 端点：`POST /api/v1/conversations/events`、
`GET /api/v1/conversations`、`GET /api/v1/conversations/{id}/events`、
`POST /api/v1/conversations/{id}/deletions`、删除 ACK 与进度查询。
`GET /__fixture/state` 同时返回 `conversation_heads`、`conversation_events`、
`conversation_tombstones` 与 `conversation_deletions`。

样例服务（固定夹具：workspace_W / main / head 40 / p@7 / q 墓碑 / B 已 ACK 40）：

```powershell
lanxi-fixture-server --port 18080
# 默认 device_A 持有 lease-A-17；--no-lease 允许首个设备取得租约
```

`GET /__fixture/state` 返回样例服务内部状态（路径版本与哈希、各设备 ACK、
回执、事件序号、请求日志），仅供测试与证据采集，不属于客户端协议。

### 供 C0 真实代理调用的接口约定

C0 原单联调回执列出四项上游缺口；本 CLI 对应实现如下（均可加 `--json`）：

| C0 请求 | CLI 入口 | 返回/持久化 |
|---|---|---|
| `POST /schedule`（策略与 `next_due_at`） | `config --policy <high\|12h\|24h\|on-enter>`；`status`/`config` 的 `schedule` 字段 | SQLite `meta`：`schedule_policy`、`schedule_last_sync_at`、`schedule_last_success_at`、`schedule_next_due_at`、`schedule_enter_requested_at` |
| `POST /enter` | `enter [--delay-ms 5000] [--no-sync]` | `on-enter` 下记录 `enter_requested_at`，到期后执行真实 `sync`；连续进入合并为一次 |
| `POST /lease/acquire` | `lease acquire\|renew\|release\|status` | 返回 `lease_id`、`device_id`、`fencing_token`、`expires_at`；取得的租约持久化，后续 `sync` 复用且不自动释放 |
| `POST /resolve` | `conflict list`；`conflict resolve --conflict-id <id> --action keep-local\|keep-remote\|merge\|accept-delete [--file <合并结果>]` | 冲突双方副本保留；解决后删除该路径旧待传项，下一次 `sync` 以最新远端基线重新提交或确认。`accept-delete` 仅在远端为删除墓碑时允许，远端文件仍存在时拒绝且不改变文件/待传/冲突记录 |

- **四档**：`high` 随时可处理；`12h`/`24h` 从最近一次成功同步起计时；`on-enter`
  只在进入项目后到期。到期时间跨进程持久化，进程退出不丢失。
- **手动合流**：使用 `merge` 或 `sync` 立即执行；仍先核对 Git 分支，发布前取得
  写租约；分支不符退出 2，租约不可用保留待传任务并以错误报告。
- **调度驱动**：`sync --scheduled` 未到期时返回 `{"skipped":true,"reason":"not_due",
  "schedule":{...}}`，退出 0；到期后才访问服务端。
- `event_id` 仍只作不透明标识，连续性与幂等使用 `(workspace_id, stream, seq)`。

## 目录与状态

```text
sync/
  Cargo.toml            零依赖包清单
  lib.rs                公共入口
  engine.rs             同步编排、恢复、快照对账、冲突留存
  scan.rs               本地扫描/过滤/路径安全/outbox
  branch.rs             .git/HEAD 与 merge/rebase 状态核对
  sqlite.rs             系统 SQLite 动态加载与最小绑定
  store.rs              SQLite 表与事务
  protocol.rs           协议对象与规范化请求摘要
  conversation.rs       P2 会话发件箱、投影、墓碑与删除请求
  conversation_store.rs P2 会话 SQLite 表访问
  http.rs               自测用的最小 HTTP/1.1 客户端
  sha256.rs             纯 Rust SHA-256
  json.rs               最小 JSON（整数、字符串、对象、数组）
  fixture_server.rs     协议样例服务（P1 文件 + P2 会话）
  bin/lanxi-sync.rs     桌面黑盒命令
  bin/lanxi-fixture-server.rs
  tests/end_to_end.rs   P1 端到端与 CLI 黑盒测试
  tests/conversations.rs P2 会话端到端与 CLI 黑盒测试
  evidence/             本次交付证据（P2 在 evidence/p2/）
```

项目内状态目录 `<项目>/.lanxi-sync/`（扫描时排除）：

```text
state.sqlite3   路径基线、待传、应用记录、冲突、游标、ACK 日志、回执
outbox/         扫描时固定的待传字节（内容寻址）
objects/        已校验的远端对象缓存
trash/          应用替换/删除前保留的原件
conflicts/      冲突双方副本；上传被拒与事件应用冲突都会留存
conversation-summaries/  已校验的隔离 Markdown 摘要（P2）
config.json     工作区、设备、服务地址、分支与令牌
```

## 关键行为

1. **先落盘再确认**：应用记录先写 `PREPARED`；远端对象校验后写同卷临时文件、
   `sync_all`、原子替换并复核实际哈希；路径基线、应用结果与连续游标在同一个
   SQLite 事务提交后，才发送 ACK。
2. **连续游标**：`advance_cursor` 只允许 `seq = last_applied + 1`；失败、写盘
   未完成或事件缺口都会停在最后完整序号。重启先恢复未完成应用记录：
   文件已是目标 → 补记；仍是预期基线 → 重试；第三种内容 → 留存冲突。
3. **分支核对**：读取 `.git/HEAD`（含 worktree 的 `gitdir:`）与
   `MERGE_HEAD`、`CHERRY_PICK_HEAD`、`REVERT_HEAD`、`BISECT_LOG`、
   `rebase-merge` / `rebase-apply`。分支不符或 Git 操作未结束时不扫描发布、
   不应用远端事件。非 Git 项目允许同步。
4. **断线重试**：待传任务持久化，网络错误后保留原 `operation_id`、内容与摘要；
   重试由服务端按回执幂等处理。扫描不会用新内容覆盖已尝试发送的任务。
5. **冲突留存**：本机内容与事件预期基线不一致时，主路径不覆盖；本机副本写入
   `conflicts/<label>/local/`，远端内容写入 `conflicts/<label>/remote/`（删除
   则写 `remote-DELETED.json`），登记冲突后才推进游标并 ACK。待传提交被
   `base_version_mismatch` / `operation_id_conflict` 拒绝时也尽力保存双方字节。
6. **快照恢复**：收到 410 `history_expired` 后按 `snapshot_id` 取同一固定快照，
   逐项核对并应用；全部落盘后在同一事务登记 `snapshot_seq` 并 ACK，再从
   `snapshot_seq + 1` 补拉增量事件。
7. **重命名事件**：按 P1 联调补充约定读取 `from_path`、`from_base_version` 与
   `from_new_version`，目标路径按目标版本写入，源路径登记墓碑；两步在同一事务
   内提交后才推进游标。源路径本机内容分叉时留存双方并登记冲突。
8. **初始基线**：首次同步读取 `/manifest`，本机缺失的文件写入，内容不同的文件
   作为冲突双方留存，不静默覆盖，也不把陈旧本地文件当作新修改上传。
9. **事件标识**：`event_id` 视为不透明字符串，连续性与幂等键使用
   `(workspace_id, stream, seq)`；对象上传按本机字节长度发送 `Content-Length`
   并以 SHA-256 校验内容。

### P2 会话行为

1. **先持久化再调适配器**：`ConversationEngine::send` 先在同一事务写入
   `conversation_outbox`；SQLite 写入失败返回 `persisted=false`、
   `retained_input=true`，适配器不会被调用。写入成功后才置 `dispatching`
   并调用 `ConversationAdapter::deliver`。
2. **发件箱双状态**：`status` 表示来源适配器（`pending` / `dispatching` /
   `unknown` / `confirmed`），`mirror_status` 表示镜像事件提交（另有
   `waiting` / `blocked`）。镜像事件只有在适配器确认后才提交，事件的
   `status` 字段使用该确认状态；重试使用同一来源事件 ID 与稳定内容。进程在
   调用中退出时，下次打开引擎把 `dispatching` 恢复为 `unknown`，不会自动
   重发；只有适配器 `probe` 返回 `NotDelivered` 才回到 `pending`。
3. **镜像回执丢失**：提交已到达服务端但响应丢失时记 `mirror unknown`；重连后
   必须完整拉取该线程事件并确认来源事件 ID 不存在，才回到 `pending` 重发一次。
   若事件已存在则直接确认，不重复提交。
4. **连续游标投影**：每个线程维护 `last_applied_seq`；只有 `seq =
   last_applied + 1` 才在同一 SQLite 事务内插入投影并推进游标。同一
   `(thread_id, device_id, source_event_id)` 只保留一条，重复事件只核对序号。
   远端事件应用不调用适配器，历史回放没有工具执行副作用。
5. **墓碑优先**：同步先处理 `GET /api/v1/conversations` 的 `tombstones`；本机
   持久化墓碑、删除线程投影与全部待传/待核对项，调用
   `ConversationAdapter::clear_native` 成功后，才发送删除 ACK。收到事件 410
   时同样清除投影并核对墓碑。重启或再次同步不会复活旧线程。
6. **摘要与删除**：请求删除前先写并复核隔离 Markdown 摘要的 SHA-256，再核对
   目标线程已提交摘要事件（`item_id` 匹配且 `sha256(content)` 等于
   `summary_sha256`），确认来源发件箱空闲且适配器报告原生删除条件满足，最后
   才提交删除。同一删除 ID 重试返回原回执，参数不同返回冲突。

## 测试覆盖

| 用例 | 验证点 |
|---|---|
| `protocol_fixtures_json_hashes_and_digests_match` | 逐字节复算 `fixtures.json` 哈希与 op-1…op-9 请求摘要 |
| `two_device_sync_records_file_hashes_and_acks` | A 扫描→对象→提交→回执，B 拉取→应用→ACK；两端文件哈希与服务端 ACK |
| `rename_event_moves_target_and_records_source_tombstone` | 远端重命名事件写目标、删源路径并登记源墓碑（`from_new_version`） |
| `interruption_after_file_write_before_cursor_commit_recovers_then_acks` | 文件落盘后、游标事务前中断；重启补记且只 ACK 41 |
| `write_failure_does_not_advance_cursor_or_ack` | 写盘失败时游标 40、服务端 ACK 40；恢复后 41 |
| `conflict_copy_write_failure_blocks_ack_until_retry` | 冲突副本写失败不得 ACK；恢复后留存双方并 ACK |
| `branch_switch_and_unresolved_merge_pause_before_any_ack` | 切分支/未解决 merge 暂停；回登记分支后恢复 |
| `reconnect_fork_retains_both_sides_and_still_acks` | 离线分叉：本机主路径不覆盖，双方副本留存，游标与 ACK 推进 |
| `stale_writer_conflict_retains_local_and_remote_bytes` | 过期基点提交被拒后，本机与远端字节都留存 |
| `snapshot_recovery_acknowledges_snapshot_before_later_events` | 410→快照 42→ACK 42→事件 43→ACK 43，不 ACK 41 |
| `lost_response_retries_same_operation_id_without_duplicate_event` | 提交成功但响应丢失：原 ID 重试，事件只增加一次 |
| `schedule_policy_persists_and_gates_scheduled_sync` | 12h 到期时间跨进程持久化；未到期跳过，切 high 后执行 |
| `enter_records_delay_and_syncs_when_due` | on-enter 记录约 5 秒到期；到期后真实同步 |
| `lease_commands_acquire_renew_release_and_status` | 独立租约取得/续租/释放/查询与服务端状态一致 |
| `conflict_commands_resolve_keep_remote_then_resubmit_keep_local` | keep-remote 恢复远端字节；keep-local 后以最新基线成功重提交 |
| `accept_delete_rejected_when_remote_file_still_exists` | 远端文件仍存在时拒绝 accept-delete，文件/待传/冲突不变 |
| `transient_ack_connection_reset_is_retried_without_failing_the_report` | ACK 首次连接重置、同轮重试成功；保留警告但不误报失败 |
| `manual_merge_checks_branch_before_upload` | 手动合流在分支不符时暂停且不上传 |
| `blackbox_cli_status_and_sync_demo_writes_evidence` | `lanxi-sync init/status/sync --json` 黑盒驱动并写出证据 |

### P2 会话测试

| 用例 | 验证点 |
|---|---|
| `persistence_failure_retains_input_and_never_calls_adapter` | 发件箱写入失败时保留输入、不调用适配器、不发事件 |
| `adapter_lost_receipt_stays_unknown_across_restart_and_only_not_delivered_resends` | 适配器回执丢失→unknown；重启不重发；确认未投递后才回 pending 并只投递一次 |
| `process_exit_during_adapter_call_recovers_as_unknown` | 调用中进程退出后由 dispatching 恢复 unknown |
| `offline_bubble_is_visible_and_reconnect_posts_mirror_once` | 协调服务离线时本机气泡可查，重连镜像只提交一次且不重复显示 |
| `mirror_unknown_without_server_commit_is_proven_absent_then_resent_once` | 服务端未提交的 unknown 只有完整查询确认为不存在后才重发一次 |
| `remote_events_apply_once_with_continuous_cursor_without_tool_execution` | 三类别事件连续应用、同来源事件去重、同 ID 换内容 409、历史回放不调用工具 |
| `offline_deletion_clears_projection_and_pending_items_after_restart` | B 离线期间删除：重连先应用墓碑、清投影/待传、ACK 可查，重启不复活，迟到事件 410 |
| `deletion_ack_waits_for_native_cleanup_then_retries` | 原生缓存清理未确认时不发删除 ACK；恢复后重试并 ACK |
| `deletion_request_is_idempotent_and_rejects_changed_summary` | 同删除 ID 同参数返回原回执，换摘要哈希返回冲突；本地摘要哈希先校验 |
| `deletion_request_requires_verified_target_summary_and_idle_source` | 目标摘要未确认或来源仍有待确认发送时拒绝删除 |
| `blackbox_cli_conversation_flow_writes_evidence` | `lanxi-sync conversation ... --json` 黑盒驱动并写出证据 |
| `sync_error_response_codes_are_stable` | 样例服务与客户端的会话错误码一致 |

## 未验证与限制

- **真实 B1 服务与 PostgreSQL 未联调**；本单使用同目录协议样例服务，
  `workspace_W` 固定夹具与固定时间 t0。阶段签收仍需 A/B/C 真实联调。
- 自测 HTTP 客户端**只支持 `http://`**，未实现 TLS、代理、重定向与长连接复用；
  正式桌面应由 Tauri/reqwest HTTPS 客户端替换这一层（`engine` 的调用边界已隔离）。
- 租约：样例服务不做真实过期判断；独立 `lease acquire` 的租约持久化并跨命令
  复用，`sync` 使用已有租约且不自动释放。过期以服务端判定为准，`status` 中的
  `expired` 只是本机时钟近似。核心尚未内置 `renew_after_seconds` 定时线程；
  真实代理需按返回的 `expires_at` 定时调用 `lease renew`。
- 调度：`sync` 默认立即执行（兼容旧入口并提供手动合流）；自动调度使用
  `sync --scheduled` 或 `enter`。四档的到期时间持久化在 SQLite，但没有常驻
  定时器，由桌面/代理进程轮询。
- SQLite 通过系统动态库加载；不同 Windows 版本的 WinSQLite 版本差异、数据库
  损坏恢复、多进程并发访问未验证。单进程内使用 `BEGIN IMMEDIATE` 与
  `synchronous=FULL`。
- 扫描跳过符号链接与默认排除目录；不处理大小写不敏感文件系统的路径碰撞。
  本机重命名仍按删除+新增上传（未做重命名检测）；远端 `file.renamed` 事件已按
  目标写入 + 源墓碑应用。未实现文件分块、LFS 或子模块。
- 对象与冲突副本按整文件读入内存；超大文件、配额耗尽与断电容灾未验证。
- `config.json` 的令牌目前以明文保存在 Git 外状态目录；正式版应迁移到系统凭据
  存储。`--token` 未在帮助中强调，默认等于设备 ID。
- 真实 Codex 续接与目标机执行不属于本单，见 C0/C1 工单。

### P2 待联调与协议假设

- **真实 B2 Go/PostgreSQL 服务未联调**。自测使用本包样例服务；双端联调须由
  负责人用 B2 服务复跑同一组用例。
- 样例按 P2 协议文本做了以下可执行解释，B2 实现如有差异需负责人裁决：
  - 事件提交成功响应为 `{replayed, receipt:{thread_id, source_event_id, seq,
    event}}`；客户端也接受扁平 `seq`/`thread_id` 字段。
  - 事件对象除请求字段外包含服务端分配的 `seq` 与来源 `device_id`。
  - `GET /api/v1/conversations` 返回 `{conversations:[{thread_id,head_seq}],
    tombstones:[...]}`；410 的 `error.details.tombstone` 可带墓碑。
  - `summary_sha256 = sha256(target 事件 content)`，目标事件按
    `target_item_id` 匹配；客户端与样例服务都按此校验。
  - 删除进度查询为 `GET /api/v1/conversations/{id}/deletions/{deletion_id}`，
    返回 `{tombstone, acks, acknowledged_devices}`。
- 本包没有定义会话事件 ACK：P2 协议只规定删除 ACK；连续游标以本机成功应用
  并在同一事务落盘为准。
- `dispatching → unknown` 的恢复假设单进程独占状态目录；多进程同时打开同一
  项目时可能把另一进程正在进行的调用误判为 unknown，正式桌面应保证单写者。
- 镜像 unknown 的“确认未投递”依赖完整读取该线程事件列表；服务端分页或错误
  响应不完整时保持 unknown，不做自动重发。
- 样例服务不实现真实配额、限流、TLS、服务端快照清理与并发事务；真实原生
  Codex 适配器、审批执行与真实线程验收由负责人接入。

## 证据

`evidence/` 内包含：测试输出、命令记录、测试清单、CLI 黑盒输出与服务端状态、
文件 SHA-256 清单。P2 交付证据在 `evidence/p2/`：全量 `cargo test` 输出、
会话 CLI 黑盒输出、样例服务会话状态、命令记录与文件 SHA-256 清单。
复跑命令见 `evidence/commands.txt`；P2 黑盒命令见
`evidence/p2/cli/commands.txt`。
