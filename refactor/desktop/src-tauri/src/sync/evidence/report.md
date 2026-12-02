# A1 / P1 本机同步核心交付证据（候选版本 2）

- 状态：**待审核**
- 日期：2026-12-02
- 实际模型：`deepseek-flash`（Claude Code CLI，DeepSeek 官网 Anthropic 端点）
- 基线 HEAD：`6ebab7998c32807877280e63323050ebfba4f6ad`（`candidate/a0`，无远程）
- 候选目录：`refactor/desktop/src-tauri/src/sync/`
- 协议输入：B0 冻结草案 `refactor/docs/protocol-draft/`（`lanxi.v0-draft.1`）
- 共享输入核对：`git diff --stat 6ebab799 a27883fb -- refactor/docs/P0验收与P1输入.md refactor/docs/protocol-draft refactor/tests/initial-import` 为空；P1 输入与派单提交一致。
- 执行期间 `refactor/docs/P0验收与P1输入.md` 出现未提交的「P1 联调补充约定」6 行新增（本会话未修改该文件）。本实现已对齐：事件按 `seq` 连续、`event_id` 不透明；对象按本机字节长度发送 `Content-Length` 并以 SHA-256 校验；重命名事件/回执读取 `from_new_version` 并登记源墓碑。

## 结论

候选版本 2 完成 P1 核心与真实联调续项，42 项自测连续三次完整通过：

- 23 项单元测试；19 项端到端/CLI 黑盒测试。
- 协议夹具复核 160/160；`ALL CHECKS PASSED`。
- 无未通过项。未验证项见文末。

本轮在候选版本 1 基础上增加：

1. **四档调度与持久化到期时间**：`high`、`12h`、`24h`、`on-enter`；
   策略、`last_sync_at`、`last_success_at`、`next_due_at`、`enter_requested_at`
   写入 SQLite `meta`；`sync --scheduled` 未到期返回 `skipped`。
2. **进入约 5 秒同步**：`enter` 记录进入时间与到期时间，on-enter 下等待
   约 5 秒后执行真实同步；连续进入合并为一次；`--no-sync` 供调度器自行控制。
3. **独立租约**：`lease acquire|renew|release|status`，租约持久化并被后续
   `sync` 复用且不自动释放；取得/续租/释放返回 `lease_id`、`fencing_token`、
   `expires_at`。
4. **冲突处理命令**：`conflict list`；`conflict resolve --action
   keep-local|keep-remote|merge|accept-delete [--file]`。解决后删除该路径旧
   待传项，下一次 `sync` 以最新远端基线重新提交或确认。
5. **手动合流**：`merge` 立即同步，先核对 Git 分支、发布前取得写租约；分支
   不符退出 2。
6. **ACK 连接重置修复**：HTTP 传输错误自动重试（最多 3 次）；夹具服务端
   以 FIN 关闭；同一轮较早 ACK 失败被后续成功覆盖时降为警告并保留原文，
   不再把最终报告误标为失败。新增专门用例，并连续三次跑完整套件。
7. **accept-delete 契约对齐桌面**：仅当冲突的远端状态为删除墓碑时允许
   `accept-delete`；远端文件仍存在时拒绝，保持本机文件、待传队列与冲突记录
   不变。新增 `accept_delete_rejected_when_remote_file_still_exists` 回归。

## 关键实测

| 场景 | 观察值 |
|---|---|
| A 保存 v8、B 应用 | A/B 文件 SHA-256 均为 `0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263`；服务端 `p` 版本 8；B ACK 41 |
| 重命名 `p → r` | 目标 `r` 为 v1/v7 字节；源 `p` 墓碑 v8；游标/ACK 41 |
| 文件落盘后、游标事务前中断 | 中断后本机 v8、游标 40、应用记录 `file_written`、服务端 ACK 40；恢复后游标/ACK 41 |
| 写盘失败 / 冲突副本写失败 | 游标不前进、不 ACK；恢复后正确应用或留存双方 |
| 切分支 / 未解决 merge | `branch_mismatch`、`git_operation_in_progress:merge` 暂停；不上传、不应用、不 ACK |
| 离线分叉 / 过期基点 | 本机主路径不覆盖；双方副本留存后再 ACK |
| 410 快照恢复 | 快照 42 对账 → ACK 42 → 事件 43 → ACK 43；ACK 日志无 41 |
| 响应丢失重试 | 原 `operation_id` 重试；服务端只提交一次 |
| ACK 响应丢失 | 首次 ACK 的 3 次传输尝试均失败后，同轮第二次 ACK 成功；`complete=true`，警告保留原始失败；服务端 ACK 41 |
| 12h 调度 | 成功同步后 `next_due_at` ≥ now+12h；`sync --scheduled` 返回 `skipped:not_due`；切 high 后执行 |
| on-enter | `enter --no-sync --delay-ms 5000` 持久化约 5 秒到期；到期后真实同步 |
| 独立租约 | `lease-A-17/17` 取得、续租保持代次、释放后服务端租约为空 |
| 冲突解决 | keep-remote 恢复远端 v8 字节；keep-local 后以最新基线成功重提交（服务端 v10、游标 43）；远端文件仍存在时 accept-delete 被拒绝且状态不变 |
| 手动合流 | feature 分支下 `merge` 暂停，退出 2，不上传 |

## 供 C0 真实代理调用的接口

| C0 请求 | CLI 入口 | 关键 JSON/持久化 |
|---|---|---|
| `POST /schedule` | `config --policy <p>`；`status`/`config` 的 `schedule` | `policy`、`next_due_at`、`due`、`last_success_at`（SQLite meta） |
| `POST /enter` | `enter [--delay-ms 5000] [--no-sync]` | `entered`、`schedule`、可选 `report/status`；on-enter 约 5 秒后真实同步 |
| `POST /lease/acquire` | `lease acquire\|renew\|release\|status` | `lease_id`、`device_id`、`fencing_token`、`expires_at` |
| `POST /resolve` | `conflict list` / `conflict resolve ...` | 冲突双方副本、`resolved`、`action`、`path`、`local_sha256` |
| 手动合流 | `merge`（或 `sync`） | 立即同步；分支不符退出 2；写租约不可用保留待传并报错 |

## 复跑

```powershell
# 协议夹具
node refactor/docs/protocol-draft/verify-fixtures.cjs

# Rust 自测（本目录；零第三方依赖）
export PATH="C:/Users/gjh/vscodePronject/codexDesk/.local/review-1202/rustup-review-mirror/toolchains/stable-x86_64-pc-windows-gnu/bin:$PATH"
export CARGO_TARGET_DIR="$PWD/target"
cargo test -- --test-threads=1
```

预期：42 项测试全部通过（23 单元 + 19 端到端/CLI 黑盒），退出码 0；
夹具复核 160 checks passed。共享工具链只读，`target/` 与 `.toolchain/` 不交付。

## 交付文件（源码）SHA-256

| 文件 | SHA-256 |
|---|---|
| `Cargo.toml` | `cead8dba282e6317aa0bef7429ef28cb678eaee89b9a75e2de39e98df3acbdba` |
| `Cargo.lock` | `c4364dc43b0d96523a4b98cdc56f5c49406ad836a6dddb7103c6c39b8e0743ed` |
| `.gitignore` | `c8f83c287f0fbcf84b747acafbcfa55a2b3aa7ade40accc1c1b514e5d75c2bf4` |
| `README.md` | `c9767da58894db842dda2528ccfaab0d938f199b6ecf58c5ba2e9aebb2133702` |
| `lib.rs` | `c7a0a9c48ba744ffc3dcc14d1121e8e61822074eae53174410b82007ce115de7` |
| `error.rs` | `12abd462c0310fcfc501948bec787c9e0d28c40b2582ed191abad60a0d017ad0` |
| `json.rs` | `499e851073a59ceb12e45538a6bd278db2b51f0272d128b54529d363de747a36` |
| `sha256.rs` | `6a384f100558f13c92a5c87cb9945e24d98f3a4ba95dca1c28b618c9fc0ce263` |
| `sqlite.rs` | `4226f23ab8455de2621dbd42703f16dd299d69600a622c3cbf0cb029463c5008` |
| `store.rs` | `d65482cbe49c5b3e2ba618fc835ed4113ffdf7ce71dab17a88bad6e40194129e` |
| `branch.rs` | `e09d0c0f631ad7a7d7cf4551dcada2e9ce569b0a1bf4057fd969cb65ebddcc7f` |
| `scan.rs` | `570ae2fbb8f05e5bbfa1378bc904ab48002148842ede840a549243b27fe1ce44` |
| `schedule.rs` | `8d9912c4252255d9bb711e03f0355679ef3b3191d3a46bb1cd6019a38815a956` |
| `protocol.rs` | `9438fbfe176ede2a55b7189c44636aa85907ab92edc8f03fb138a756c858a501` |
| `http.rs` | `954a624504473ad427c697fd4238911ee9a3c81056009ae805f9918abbf96baf` |
| `engine.rs` | `c63e2c43697a2feced152468ce74775a45a211f02a49cdac7647eee5029fa7c7` |
| `fixture_server.rs` | `d877a58d56323e2d70508d814e49a30ec017896b2f30e13282195014f89d8d73` |
| `bin/lanxi-sync.rs` | `7e9d9d4b95373f6802ea25a6148408c59ecd3e471670c4fa2f31ab498767b3ed` |
| `bin/lanxi-fixture-server.rs` | `326bfd5f7a1fbe6e33d57f7a76284aebaf5369e377de2fd9fd4acd760ce4f95e` |
| `tests/end_to_end.rs` | `022ea37c9862921c25e206d6b9d3ed465003d0ff652cd32e749210a030803a9a` |

除清单自身外的 54 个交付文件与 SHA-256 见 `evidence/diff-manifest.csv`
（20 个源码 + 34 个证据；连同清单共 55 个交付文件）。

## 证据文件

| 文件/目录 | 内容 |
|---|---|
| `evidence/test-output.txt` | 完整 `cargo test -- --test-threads=1` 输出（41 passed） |
| `evidence/protocol-fixtures-check.txt` | 共享夹具 160 checks passed |
| `evidence/commands.txt` | 环境、共享工具链、基线与复跑命令 |
| `evidence/cli/` | 测试内 CLI 黑盒：同步、12h/on-enter/high 调度、scheduled skip、租约、冲突列表、服务端状态 |
| `evidence/cli-manual/` | 独立可执行文件 + 独立样例服务进程的基础双端同步 |
| `evidence/conflict/` | 冲突列表、keep-remote、keep-local 重提交、最终状态 |
| `evidence/diff-manifest.csv` | 交付文件与 SHA-256 |
| `evidence/report.json` | 机器可读摘要 |

## 未验证项与限制

1. 真实 B1 Go 服务、PostgreSQL、HTTPS 与真实跨设备网络仍未联调；本单使用同目录
   协议样例服务与固定时间 t0。真实联调由负责人/C0 复跑。
2. 自测 HTTP 客户端只支持 `http://`；正式桌面应由 Tauri/reqwest HTTPS 客户端替换。
3. 租约过期以服务端为准，`status.expired` 是本机时钟近似；未内置
   `renew_after_seconds` 定时线程，真实代理需按 `expires_at` 定时 `lease renew`。
4. 调度持久化到期时间，但没有常驻定时器；由桌面/代理轮询 `sync --scheduled`
   或调用 `enter`。
5. SQLite 损坏恢复、多进程并发、大小写不敏感路径碰撞、LFS、子模块、分块上传、
   超大文件、配额耗尽、断电容灾未验证；本机重命名检测仍未实现（远端重命名
   事件已应用）。
6. `config.json` 令牌为明文（Git 外状态目录）；正式版应迁移系统凭据存储。
7. 真实 Codex 接续、目标机执行与桌面 UI 由 C0/C1 验证。
