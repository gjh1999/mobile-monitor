# A1 · Rust 本机文件同步核心（P1 隔离候选）

本包位于 `refactor/desktop/src-tauri/src/sync/`，实现澜汐 P1 的本机同步核心：
本地扫描、分支核对、SQLite 待传队列与应用记录、连续游标、断线重试、冲突双方
留存、协议快照对账，以及供桌面黑盒驱动的命令。

协议输入为 B0 冻结草案 `refactor/docs/protocol-draft/`（`lanxi.v0-draft.1`）。
本包不修改协议、公共接口或 `src-tauri` 其他目录。

## 构建与自测

```powershell
cd refactor/desktop/src-tauri/src/sync
cargo test
```

- Rust 1.75+；本包**零第三方依赖**，`cargo test` 不需要访问 crates.io。
- Windows 通过系统 `winsqlite3.dll` 访问 SQLite（找不到时依次尝试
  `sqlite3.dll`、`LANXI_SQLITE3_DLL`）。Unix 通过 `dlopen` 加载 `libsqlite3`。
- 测试夹具与二进制都在 `target/` 下生成，已被 `.gitignore` 排除。
- 预期：33 项测试全部通过（21 项单元测试 + 12 项端到端/黑盒测试）。

## 桌面黑盒命令

```powershell
# 初始化项目状态（写入 <项目>/.lanxi-sync/config.json）
lanxi-sync init --project-dir <项目目录> --device-id device_B ^
  --server-url http://127.0.0.1:18080 --workspace-id workspace_W

# 查询本机状态（文件哈希、基线、待传、冲突、游标与 ACK），输出机器可读 JSON
lanxi-sync status --project-dir <项目目录> --json

# 触发一次同步：扫描、上传、拉事件、应用、ACK
lanxi-sync sync --project-dir <项目目录> --json
```

- `init` 必须提供 `--device-id`、`--server-url`；`--workspace-id` 缺省为
  `workspace_<目录名>`，对接 B1 时请显式传入。
- `status`/`sync` 优先使用命令行参数，缺省读取 `.lanxi-sync/config.json`。
- 退出码：`0` 完成；`2` 因分支/租约暂停；`3` 完成但有错误；`1` 致命错误。
- `--json` 输出一次同步报告与同步后的完整状态；黑盒用例应只读取 stdout。

样例服务（固定夹具：workspace_W / main / head 40 / p@7 / q 墓碑 / B 已 ACK 40）：

```powershell
lanxi-fixture-server --port 18080
# 默认 device_A 持有 lease-A-17；--no-lease 允许首个设备取得租约
```

`GET /__fixture/state` 返回样例服务内部状态（路径版本与哈希、各设备 ACK、
回执、事件序号、请求日志），仅供测试与证据采集，不属于客户端协议。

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
  http.rs               自测用的最小 HTTP/1.1 客户端
  sha256.rs             纯 Rust SHA-256
  json.rs               最小 JSON（整数、字符串、对象、数组）
  fixture_server.rs     协议样例服务
  bin/lanxi-sync.rs     桌面黑盒命令
  bin/lanxi-fixture-server.rs
  tests/end_to_end.rs   端到端与 CLI 黑盒测试
  evidence/             本次交付证据
```

项目内状态目录 `<项目>/.lanxi-sync/`（扫描时排除）：

```text
state.sqlite3   路径基线、待传、应用记录、冲突、游标、ACK 日志、回执
outbox/         扫描时固定的待传字节（内容寻址）
objects/        已校验的远端对象缓存
trash/          应用替换/删除前保留的原件
conflicts/      冲突双方副本；上传被拒与事件应用冲突都会留存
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
| `blackbox_cli_status_and_sync_demo_writes_evidence` | `lanxi-sync init/status/sync --json` 黑盒驱动并写出证据 |

## 未验证与限制

- **真实 B1 服务与 PostgreSQL 未联调**；本单使用同目录协议样例服务，
  `workspace_W` 固定夹具与固定时间 t0。阶段签收仍需 A/B/C 真实联调。
- 自测 HTTP 客户端**只支持 `http://`**，未实现 TLS、代理、重定向与长连接复用；
  正式桌面应由 Tauri/reqwest HTTPS 客户端替换这一层（`engine` 的调用边界已隔离）。
- 租约：样例服务不做真实过期判断；核心每轮同步获取一次租约，收到
  `lease_expired`/`lease_fenced` 后清空并尝试重新取得。桌面应使用
  `renew_after_seconds` 做定期续租；该调度未在本单实现。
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

## 证据

`evidence/` 内包含：测试输出、命令记录、测试清单、CLI 黑盒输出与服务端状态、
文件 SHA-256 清单。复跑命令见本目录 `evidence/commands.txt`。
