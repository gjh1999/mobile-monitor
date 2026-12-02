# A1 / P1 本机同步核心交付证据

- 状态：**待审核**
- 日期：2026-12-02
- 实际模型：`deepseek-flash`（Claude Code CLI，DeepSeek 官网 Anthropic 端点）
- 基线 HEAD：`6ebab7998c32807877280e63323050ebfba4f6ad`（`candidate/a0`，无远程）
- 候选目录：`refactor/desktop/src-tauri/src/sync/`
- 协议输入：B0 冻结草案 `refactor/docs/protocol-draft/`（`lanxi.v0-draft.1`）
- 共享输入核对：`git diff --stat 6ebab799 a27883fb -- refactor/docs/P0验收与P1输入.md refactor/docs/protocol-draft refactor/tests/initial-import` 为空，说明本副本的 P1 输入与派单提交一致。

## 结论

P1 本机同步核心已实现并通过 33 项自测：

- 21 项单元测试：JSON/SHA-256/SQLite/扫描/分支/游标/协议摘要/夹具哈希。
- 12 项端到端与 CLI 黑盒测试：双设备同步、重命名事件、写入中断恢复、写盘失败、
  冲突副本写失败、切分支与未解决 merge、离线分叉、过期基点冲突、410 快照恢复、
  响应丢失原 ID 重试、`lanxi-sync init/status/sync --json` 黑盒驱动。

执行期间共享输入 `refactor/docs/P0验收与P1输入.md` 出现未提交的「P1 联调补充
约定」（本会话未修改该文件）。本实现已对齐其中三条：事件连续性使用 `seq`、
`event_id` 不透明；对象上传按本机字节长度发送 `Content-Length` 并以 SHA-256
校验；重命名事件与回执读取 `from_new_version` 并登记源路径墓碑。
- 协议夹具独立复核：`verify-fixtures.cjs` 160 checks passed，最后一行
  `ALL CHECKS PASSED`。
- 无未通过项。未验证项见文末。

## 关键实测

| 场景 | 观察值 |
|---|---|
| A 保存 v8、B 应用 | A/B 文件 SHA-256 均为 `0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263`；服务端 `p` 版本 8；B ACK 41 |
| 重命名 `p → r` | 目标 `r` 写入 v7 字节并获得版本 1；源 `p` 删除并登记墓碑版本 8；游标 41、ACK 41 |
| 文件落盘后、游标事务前中断 | 中断后本机已是 v8、游标仍 40、应用记录 `file_written`、服务端 ACK 40；重启恢复后游标 41、ACK 41 |
| 目标写盘失败 | 本机仍 v7、游标 40、应用记录 `prepared`、服务端 ACK 40；恢复后 v8、游标 41、ACK 41 |
| 冲突副本写失败 | 无冲突记录、游标 40、服务端 ACK 40；恢复后双方副本落盘、游标 41、ACK 41 |
| 切分支 / 未解决 merge | 分别以 `branch_mismatch`、`git_operation_in_progress:merge` 暂停，不上传、不应用、不 ACK；回 `main` 后恢复 |
| 离线分叉 | 本机主路径保持用户内容；`conflicts/event-41/local/...` 与 `remote/...` 保存双方字节；游标 41、ACK 41 |
| 过期基点提交 | 409 `base_version_mismatch` 后本机与远端 v8 字节均留存；随后事件应用也留存双方 |
| 快照恢复 | 410 → 固定快照 42（`p@9`、`q` 墓碑）→ ACK 42 → 事件 43（v10）→ ACK 43；ACK 日志无 41 |
| 响应丢失重试 | 服务端只产生事件 41 与 1 条回执；客户端保留原 `operation_id` 重试后清除待传项，无重复事件 |
| CLI 黑盒 | `lanxi-sync status --json` 显示 `p` v8 哈希、游标 41、ACK 41、`branch_state=ok:main` |

## 复跑

```powershell
# 协议夹具
node refactor/docs/protocol-draft/verify-fixtures.cjs

# Rust 自测（本目录；零第三方依赖）
cargo test -- --test-threads=1
```

预期：测试总数 33，0 failed，退出码 0；夹具复核 160 checks passed。
本机隔离工具链位于 `sync/.toolchain/`（已由 `.gitignore` 排除，不属于候选交付）；
标准 `cargo test` 不需要该目录，但需要环境中有 Rust 1.75+ 与系统 SQLite。

## 交付文件（源码）SHA-256

| 文件 | SHA-256 |
|---|---|
| `Cargo.toml` | `cead8dba282e6317aa0bef7429ef28cb678eaee89b9a75e2de39e98df3acbdba` |
| `Cargo.lock` | `c4364dc43b0d96523a4b98cdc56f5c49406ad836a6dddb7103c6c39b8e0743ed` |
| `.gitignore` | `c8f83c287f0fbcf84b747acafbcfa55a2b3aa7ade40accc1c1b514e5d75c2bf4` |
| `README.md` | `636e5d388e868e9f2b1fade00abee92ccab9bc483205134eba06760096abc6a7` |
| `lib.rs` | `779d88f976283ffa908474c2efc0b2ccdb1a11827e1bcb47326911fbd339e9f8` |
| `error.rs` | `12abd462c0310fcfc501948bec787c9e0d28c40b2582ed191abad60a0d017ad0` |
| `json.rs` | `499e851073a59ceb12e45538a6bd278db2b51f0272d128b54529d363de747a36` |
| `sha256.rs` | `6a384f100558f13c92a5c87cb9945e24d98f3a4ba95dca1c28b618c9fc0ce263` |
| `sqlite.rs` | `4226f23ab8455de2621dbd42703f16dd299d69600a622c3cbf0cb029463c5008` |
| `store.rs` | `6c0a4d1a60deec8db8bdaec2cf020550bd200b742cf7f44ea0ed6d6f2e47b796` |
| `branch.rs` | `e09d0c0f631ad7a7d7cf4551dcada2e9ce569b0a1bf4057fd969cb65ebddcc7f` |
| `scan.rs` | `570ae2fbb8f05e5bbfa1378bc904ab48002148842ede840a549243b27fe1ce44` |
| `protocol.rs` | `9438fbfe176ede2a55b7189c44636aa85907ab92edc8f03fb138a756c858a501` |
| `http.rs` | `0945a00a906a05b068fd92c1f454c6f7906e9a75ff98aed9ed5112e89c3a649a` |
| `engine.rs` | `59af4e447f384e2b3f7f2cb6e55430b34ad76fa6b858a78119caa118549a5fee` |
| `fixture_server.rs` | `fc32db3ea3c733d8b7a38209e9a6689214199c9e7785629e19d4d6be955baf35` |
| `bin/lanxi-sync.rs` | `27dbf57a904952e251d5be7d82ba7dacb00ac26624f610d9f8a7c14e576607c4` |
| `bin/lanxi-fixture-server.rs` | `326bfd5f7a1fbe6e33d57f7a76284aebaf5369e377de2fd9fd4acd760ce4f95e` |
| `tests/end_to_end.rs` | `383520952d7743ff082b5cc511a5b5add6da505cd167d917e434e09bbf3aec87` |

除清单自身外的 38 个交付文件与 SHA-256 见 `evidence/diff-manifest.csv`（连同清单共 39 个交付文件）。

## 证据文件

| 文件 | 内容 |
|---|---|
| `evidence/test-output.txt` | `cargo test -- --test-threads=1` 完整输出（32 passed） |
| `evidence/protocol-fixtures-check.txt` | 共享夹具 160 checks passed |
| `evidence/commands.txt` | 环境、基线与复跑命令 |
| `evidence/cli/` | `cargo test` 内 CLI 黑盒输出：A/B init→sync 报告、B status、服务端 ACK/路径状态 |
| `evidence/cli-manual/` | 独立可执行文件 + 独立样例服务进程的黑盒输出与命令 |
| `evidence/diff-manifest.csv` | 交付文件与 SHA-256 |
| `evidence/report.json` | 机器可读摘要 |

## 未验证项与限制

1. 真实 B1 Go 服务、PostgreSQL、双客户端与 HTTPS 未联调；本单使用同目录协议样例
   服务与固定时间 t0。阶段签收仍需 A/B/C 真实集成。
2. 自测 HTTP 客户端只支持 `http://`，未实现 TLS、代理、重定向与长连接复用；
   正式桌面应由 Tauri/reqwest HTTPS 客户端替换该层。
3. 租约只实现每轮同步获取一次与失效后重新取得；未实现 `renew_after_seconds`
   定时续租调度与真实过期时间判断（样例服务固定为 t0）。
4. SQLite 动态库版本差异、数据库损坏恢复、多进程并发未验证；单进程使用
   `BEGIN IMMEDIATE` + `synchronous=FULL`。
5. 扫描跳过符号链接与默认排除目录；不处理大小写不敏感路径碰撞、重命名检测、
   分块上传、LFS、子模块、稀疏检出。
6. 整文件读入内存，超大文件、磁盘配额耗尽、断电容灾未验证。
7. `config.json` 中令牌为明文（Git 外状态目录）；正式版应迁移系统凭据存储。
8. 真实 Codex 续接、目标机执行与桌面 UI 分别由 C0/C1 工单验证。
