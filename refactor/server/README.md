# LANXI P1/P2 Go 协调服务

本目录是 B0 P1 续单与 B2 P2 续单的候选实现。P1 按已签收的 `lanxi.v0-draft.1` 文件协议（`refactor/docs/protocol-draft/`）提供对象、文件版本事务、幂等回执、租约代次、连续事件、ACK、固定快照和清理。P2 按 `refactor/docs/P2会话同步协议.md` 提供会话事件去重与连续序号、摘要目标校验、原子墓碑、迟到事件 410、幂等删除和设备回执查询。数据保存在 PostgreSQL，文件内容保存在本地不可变对象目录。

状态：**候选，待负责人审核**。未合入、未发布；真实 Go/PostgreSQL 测试已在本机隔离实例运行，双端联调与 Codex 原生适配由负责人完成。

## 1. 目录

| 路径 | 内容 |
|---|---|
| `cmd/lanxi-server/` | `serve`、`migrate`、`admin`、`cleanup` 命令 |
| `migrations/0001_init.sql` | P1 PostgreSQL 迁移（幂等，记录在 `schema_migrations`） |
| `migrations/0002_conversations.sql` | P2 会话线程、事件、墓碑与设备回执表 |
| `internal/api/` | HTTP 路由、认证、错误包络；`conversations.go` 为 P2 处理入口 |
| `internal/protocol/` | 请求/响应类型、规范化请求摘要、路径与 P2 字段校验 |
| `internal/store/` | 事务、租约、事件、回执、快照、清理；`conversations.go` 为 P2 事务 |
| `internal/objectstore/` | 按 SHA-256 寻址的不可变文件存储；写入后 fsync 并原子改名 |
| `internal/testdb/` | 真实 PostgreSQL 测试夹具；可自动启动便携实例 |
| `internal/integration/` | G1–G6、S1/S2、ACK、分页、并发、停机恢复及 P2 会话测试 |
| `scripts/run-postgres-tests.ps1` | 启动隔离 PostgreSQL、运行全部测试并写证据 |
| `scripts/start-local.ps1` | 在已有数据库上启动本地服务并输出实际地址 |
| `evidence/` | 运行证据、数据库状态快照、文件清单 |

## 2. 环境与依赖

- Go 1.24+（实测 1.27.4）。依赖只有 `github.com/lib/pq`，已 `vendor/`，离线可构建。
- PostgreSQL 13+（实测 17.12），bin 目录需含 `initdb`、`postgres` 和 `pg_ctl`（本测试入口用 `pg_ctl stop` 清理隔离实例）。真实数据库测试会为每个用例创建独立数据库并删除。
- Windows PowerShell 5.1 或 PowerShell 7。Linux/macOS 可直接使用下文的 `go test` 命令。

## 3. 迁移、初始化与启动

```powershell
# 1) 迁移
go run ./cmd/lanxi-server migrate -database-url "postgres://postgres@127.0.0.1:5432/lanxi?sslmode=disable"

# 2) 建租户、工作区、设备并加入工作区；create-device 会打印明文令牌（只打印一次）
go run ./cmd/lanxi-server admin create-workspace -database-url $env:LANXI_DATABASE_URL `
    -tenant tenant_default -workspace workspace_W -branch main -quota-bytes 16106127360
go run ./cmd/lanxi-server admin create-device -database-url $env:LANXI_DATABASE_URL `
    -tenant tenant_default -device device_A -workspace workspace_W -token token-A
go run ./cmd/lanxi-server admin create-device -database-url $env:LANXI_DATABASE_URL `
    -tenant tenant_default -device device_B -workspace workspace_W -token token-B

# 3) 启动；-listen 端口 0 由系统分配，实际地址写入地址文件并打印
powershell -ExecutionPolicy Bypass -File scripts\start-local.ps1 `
    -DatabaseUrl $env:LANXI_DATABASE_URL -ObjectsDir .\data\objects -Listen 127.0.0.1:0
```

`serve` 启动后输出 `lanxi-server listening on http://127.0.0.1:<port>`，并写入 `-address-file`。A/C 联调使用该实际地址；如需固定地址，把 `-listen` 设为 `127.0.0.1:18770` 之类的已有临时端口。

回收命令可与 `serve` 并行运行（跨进程 advisory lock 保证互斥）：

```powershell
go run ./cmd/lanxi-server cleanup -database-url $env:LANXI_DATABASE_URL `
    -objects-dir .\data\objects -workspace workspace_W `
    -keep-events 1000 -min-object-age 1h
```

数据库连接池默认最多 10 个连接；对象目录与 PostgreSQL 一样属于隔离实例。生产部署由 Caddy 终止 TLS，服务本身只监听回环或内网地址。

## 4. 测试与证据

一键真实 PostgreSQL 测试（自动 `initdb` + 直接启动 `postgres`，不依赖系统服务）：

```powershell
$env:LANXI_PGBIN = "C:\path\to\postgresql\bin"   # 含 initdb.exe、postgres.exe
# 可选：使用已有专用测试库。测试会在库内 CREATE/DROP 独立数据库。
# $env:LANXI_TEST_DATABASE_URL = "postgres://postgres@127.0.0.1:5432/postgres?sslmode=disable"
powershell -ExecutionPolicy Bypass -File scripts\run-postgres-tests.ps1
```

该脚本把完整输出、`go version`、PostgreSQL 版本和每例数据库状态写入 `evidence/run-<时间戳>/`。退出码 0 表示全部通过。

等价手工命令：

```powershell
$env:LANXI_PGBIN = "C:\path\to\postgresql\bin"
$env:LANXI_EVIDENCE_DIR = "evidence\run-manual"
go test ./... -count=1 -v -timeout 300s
```

没有设置 `LANXI_PGBIN` 或 `LANXI_TEST_DATABASE_URL` 时，集成测试会跳过并仍然通过；这只用于纯编译/协议单元测试，不能作为 P1 验收运行。

### 已覆盖场景

| 用例 | 断言 |
|---|---|
| G1 对象已落盘、事务未提交时进程退出 | 重启后无回执、路径仍为 v7、头部仍 40、对象可取；原 ID 重试恰好一次提交 |
| G2 事务提交后、响应写出前进程退出 | 重启后回执可查；原 ID 重试 `replayed=true`，不新增事件；再次重启仍存在 |
| G3 同 ID 换字节或换基线 | 409 `operation_id_conflict`，版本/头部/事件不变 |
| G4 换主后旧租约提交 | 403 `lease_fenced`；新持有人可提交 |
| G5 客户端未应用 | 服务端保留事件与对象；游标保持 40；应用后才 ACK 41 |
| G6 历史已清理 | 410 `history_expired`，快照 `snapshot_seq >= after_seq`；固定快照可读；对账后 ACK 42，再取事件 43 |
| S1 墓碑重建与免对象删除 | `q@2→q@3`，旧基点 0 拒绝且不产生事件；`file.deleted` 不需内容对象，生成 `q@4` |
| S2 同设备过期后重新取得 | 续租保留代次；重新取得分配 `lease-A-19/19`；旧租约迟到被拒；重启后回执与代次保持 |
| 跨进程上传/清理交叠 | `cleanup` 独立进程在上传文件已落盘、元数据未提交时启动；advisory lock 使其等待，上传提交后对象仍可读且字节哈希一致 |
| 其他 | 对象上传/下载/哈希不符/404/410、ACK 单调性、清单分页与过期、重命名两条路径、并发连续序号、同 ID 并发只提交一次、失败请求不绑定操作 ID |
| P2 事件去重与序号 | 同设备同线程同 `source_event_id` 同载荷返回原回执；换载荷 409 `event_id_conflict`；不同设备可复用来源 ID；线程序号从 1 连续分配，分页升序 |
| P2 事件并发 | 24 个并发写入得到 1..24 的唯一连续序号；同载荷 8 并发只提交一次；同 ID 不同载荷 8 并发仅 1 个成功，其余 409 |
| P2 删除与摘要校验 | 摘要哈希不符 409 `summary_mismatch` 且来源仍可读；目标无对应事件 409 `summary_target_not_found`；目标已删除 409 `target_thread_deleted`；同 ID 同参数重放原墓碑，换参数 409 `deletion_id_conflict`，换删除 ID 409 `thread_already_deleted` |
| P2 原子墓碑与迟到事件 | 单事务提交序号、墓碑、来源正文清理；删除后详情/事件/迟到事件均 410 `conversation_deleted`，墓碑随 410 返回；删除与 16 个迟到写入并发后来源事件为 0，线程不复活 |
| P2 设备回执 | 每设备幂等 ACK；GET 进度返回墓碑、已回执设备、成员数、待回执设备；清空全部 ACK 后墓碑仍可查询 |
| P2 重启持久性 | 关闭并重开服务后墓碑、删除序号、目标摘要哈希和设备回执保持；已删除线程的迟到事件与旧事件重放仍为 410 |
| P2 鉴权与校验 | 无 workspace_id、非法令牌、非成员、非法 kind、空来源 ID、负时间戳、越界游标、同源目标删除、非法摘要哈希、缺失目标线程分别返回 400/401/403/404 |

## 5. P2 会话 API 与实现约定

### 5.1 接口

| 方法与路径 | 说明 |
|---|---|
| `POST /api/v1/conversations/events` | 写入单条会话事件；Bearer 令牌确定来源设备；返回 `{thread_id, source_event_id, replayed, event}` |
| `GET /api/v1/conversations?workspace_id=...` | 返回 `{conversations, tombstones}`；活动线程含 `head_seq/created_at/updated_at`，墓碑含协议规定的六个字段 |
| `GET /api/v1/conversations/{id}?workspace_id=...` | 活动线程投影 `{workspace_id, thread_id, head_seq, created_at, updated_at}` |
| `GET /api/v1/conversations/{id}/events?workspace_id=...&after_seq=0&limit=100` | 返回 `{events, head_seq, has_more}`，按 `seq` 升序；另带 `workspace_id/thread_id/after_seq` |
| `POST /api/v1/conversations/{id}/deletions` | 请求 `workspace_id/deletion_id/summary_sha256/target_thread_id/target_item_id`；返回 `deletion_id` 与 `deletion` 墓碑 |
| `GET /api/v1/conversations/{id}/deletions/{deletion_id}?workspace_id=...` | 返回墓碑、设备回执列表、成员数、已回执数与待回执设备 |
| `POST /api/v1/conversations/{id}/deletions/{deletion_id}/ack` | 请求 `{workspace_id}`；按设备幂等存储回执，重复请求 `replayed=true` |

### 5.2 事务语义

- 写入事件时先锁定 `conversation_threads` 行，再在同一事务内插入事件并把 `head_seq` 推进到该事件序号。并发写入按线程串行，序号从 1 连续分配。
- 去重键为 `(workspace_id, thread_id, device_id, source_event_id)`；请求摘要覆盖全部请求字段（含 `timestamp`）。同摘要重放返回原事件与 `replayed=true`，不同摘要返回 409 `event_id_conflict`。
- 删除在同一事务内完成：锁定来源与目标线程（按字典序加锁避免死锁）、校验目标摘要事件、分配来源线程下一序号、插入墓碑、删除来源线程事件正文、推进来源线程投影。提交后来源线程的详情、事件与迟到写入均返回 410 `conversation_deleted`，并在 `details.tombstone` 返回墓碑。
- 墓碑以 `(workspace_id, thread_id)` 为主键；设备 ACK 另表存储，不以墓碑存活为条件。清空 ACK 后墓碑仍可查询。
- 所有读取使用可重复读事务，线程投影与事件页来自同一已提交快照。

### 5.3 待负责人确认项（协议未完全规定）

1. **响应外形。** 协议只列出关键字段；事件回执返回完整 `event` 与 `replayed`，删除回执返回 `deletion_id`、`replayed` 与墓碑，进度接口额外返回 `member_count/acked_device_count/pending_device_ids/acks`。
2. **事件摘要范围。** `source_event_id` 的去重比较覆盖全部请求字段（包括 `timestamp`）。客户端重试须复用原载荷；改变任一字段返回 409。
3. **删除序号。** 墓碑 `seq` 为来源线程在删除事务中分配的下一个序号（`原 head_seq + 1`）。删除后该序号没有可读事件行，墓碑即删除登记；客户端不得据此再补拉来源线程。
4. **摘要锚点。** 服务在目标线程中按 `target_item_id` 取序号最大的已提交事件，核对 `SHA-256` 原始 UTF-8 `content` 是否等于 `summary_sha256`；不限制 `kind`，建议客户端使用 `message`。
5. **重复删除。** 同 `deletion_id` 且参数一致返回原墓碑；同 ID 不同参数 409 `deletion_id_conflict`；同一线程换删除 ID 409 `thread_already_deleted`。
6. **设备回执。** 每设备每线程一条 ACK；重复 ACK 幂等。进度按工作区成员计算待回执设备；移除 ACK 不删除墓碑。
7. **工作区参数。** 设备可能属于多个工作区，因此所有会话读取都要求 `workspace_id`；事件与删除请求从请求体读取 `workspace_id`。
8. **镜像字段。** 服务只持久化协议列出的字段；未知 JSON 字段被忽略且不写入。单条 `content` 上限 256 KiB，请求体上限 1 MiB。
9. **推送。** 本单不实现 P2 WebSocket 通知；客户端通过列表与事件补拉恢复。
10. **事件 ID 格式。** 服务端生成 `cev_<工作区与线程 SHA-256 的前 16 字节>_<seq>`，避免工作区/线程 ID 拼接歧义；客户端不得解析该 ID。
11. **内容责任。** 服务端只按白名单持久化字段，不扫描 `content`；来源端必须剔除原始事件、环境值和完整命令输出后再写入。

## 6. P1 协议实现说明与待负责人确认项

已按草案实现错误包络、`replayed`、回执查询、ACK 字段、固定快照、410 快照指针、墓碑重建和租约代次。以下为草案未完全规定、本实现采用的取值，审核时可确认或退修：

1. **重命名回执字段。** `result` 在目标路径字段外增加 `from_path`、`from_base_version`、`from_new_version`；事件同样增加 `from_new_version`（架构 5.1 要求记录两条路径各自提交后版本）。草案只列了事件 `from_path/from_base_version`。
2. **事件 ID 格式。** 服务端生成 `evt_<workspace_id>_<stream>_<seq>`，例如 `evt_workspace_W_files_41`；协议样例中的 `evt_W_files_41` 视为固定夹具标签。客户端不得解析 ID。
3. **上传长度。** `PUT /objects/{sha256}` 要求 `Content-Length`，服务端据此校验长度与哈希；不支持无长度的分块上传。
4. **快照保留与分页。** 默认保留 24 小时、每页 1000 条，可用 `-snapshot-retention`、`-manifest-page-size` 调整；同一 `head_seq` 上重复请求复用同一 `snapshot_id`。
5. **工作区配额。** 默认新建工作区 15 GiB，可用 `admin create-workspace -quota-bytes` 或 SQL 调整。当前只执行工作区配额，不读取物理磁盘空闲量；物理空间下限由部署监控处理。空间不足返回 507，已提交版本仍可读。
6. **清理。** `cleanup -keep-events N` 保留最新 N 条事件；更早事件删除并推进 `history_floor_seq`。仅回收不被当前清单、保留事件或未过期快照引用的对象；同时删除无元数据的孤儿对象文件与超时上传临时文件。`-min-object-age` 默认 1 小时，保护已上传但尚未被文件操作引用的新对象；G6 测试使用 0 立即回收。
7. **跨进程对象锁。** 上传和清理在对象目录上的互斥使用 PostgreSQL 会话级 advisory lock（按工作区哈希），而不是进程内锁：上传在写文件前取得锁并持有到元数据事务提交；cleanup 在回收事务前取得锁并持有到物理删除与孤儿扫描完成。连接断开时 PostgreSQL 自动释放锁。`serve` 与独立的 `cleanup` 命令可同时运行，多实例上传也会串行化。数据库工作区行锁继续串行化文件版本/回收决策。
8. **WebSocket 未实现。** 本单只交付 HTTP 事件补拉与 ACK；草案未冻结 WS 消息，客户端可轮询 `/events`。提交后不推送通知不影响数据正确性。
9. **测试故障注入。** `serve -test-fault after_object_before_tx|after_commit_before_response`（或 `LANXI_TEST_FAULT`）仅用于真实进程停机测试，会以退出码 70 终止进程；`serve -test-hold-object-before-tx <marker>`（或 `LANXI_TEST_HOLD_OBJECT_BEFORE_TX`）在对象文件落盘后、元数据事务前暂停，直到 `<marker>.release` 出现，用于跨进程上传/清理交叠回归。生产不得设置。

## 7. 未验证项

- 未做真实双客户端（A1/C1）联调与四档调度。
- 未在真实 ECS/Caddy/TLS 环境部署；未验证大文件、分块上传和物理磁盘耗尽。
- 未实现审批流、交接状态机与 WebSocket 推送（不在本单范围）。
- P2 未接 Codex 原生适配器，也未跑真实线程的双端验收；由负责人按 B2 工单完成。
- P2 未做整库备份再恢复演练；已用重启后墓碑、事件清理和 ACK 清理验证删除状态的持久性与独立性，恢复流程由负责人在备份演练中复核。
- 未做多服务实例整体高可用和对象存储跨机共享验证；本目录已用 PostgreSQL advisory lock 覆盖同一数据库、同一本机对象目录上的上传/清理跨进程互斥。

## 8. 交付复核

负责人可按本次 `evidence/run-<时间戳>/delivery-manifest.json` 核对文件 SHA-256，用 `scripts/run-postgres-tests.ps1` 复跑全部用例；工单 B2 末尾记录基线 SHA、最短复验命令、证据目录和未验证项。P1 的复验入口仍为同一脚本，P2 用例已并入 `go test ./...`。
