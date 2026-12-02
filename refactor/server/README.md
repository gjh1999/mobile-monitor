# LANXI P1 Go 协调服务

本目录是 B0 P1 续单的候选实现：按已签收的 `lanxi.v0-draft.1` 文件协议（`refactor/docs/protocol-draft/`）提供对象、文件版本事务、幂等回执、租约代次、连续事件、ACK、固定快照和清理。数据保存在 PostgreSQL，文件内容保存在本地不可变对象目录。

状态：**候选，待负责人审核**。未合入、未发布；真实 Go/PostgreSQL 测试已在本机隔离实例运行，双端联调由 A/C 与负责人完成。

## 1. 目录

| 路径 | 内容 |
|---|---|
| `cmd/lanxi-server/` | `serve`、`migrate`、`admin`、`cleanup` 命令 |
| `migrations/0001_init.sql` | PostgreSQL 迁移（幂等，记录在 `schema_migrations`） |
| `internal/api/` | HTTP 路由、认证、错误包络 |
| `internal/protocol/` | 请求/响应类型、规范化请求摘要、路径校验 |
| `internal/store/` | 事务、租约、事件、回执、快照、清理 |
| `internal/objectstore/` | 按 SHA-256 寻址的不可变文件存储；写入后 fsync 并原子改名 |
| `internal/testdb/` | 真实 PostgreSQL 测试夹具；可自动启动便携实例 |
| `internal/integration/` | G1–G6、S1/S2、ACK、分页、并发、停机恢复测试 |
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

## 5. 协议实现说明与待负责人确认项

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

## 6. 未验证项

- 未做真实双客户端（A1/C1）联调与四档调度。
- 未在真实 ECS/Caddy/TLS 环境部署；未验证大文件、分块上传和物理磁盘耗尽。
- 未实现会话流、审批流、交接状态机与 WebSocket 推送（不在本单范围）。
- 未做多服务实例整体高可用和对象存储跨机共享验证；本目录已用 PostgreSQL advisory lock 覆盖同一数据库、同一本机对象目录上的上传/清理跨进程互斥。

## 7. 交付复核

负责人可按本目录 `evidence/` 的 `delivery-manifest.json` 核对文件 SHA-256，用 `scripts/run-postgres-tests.ps1` 复跑全部用例；工单 B0 末尾记录基线 SHA、最短复验命令和证据目录。
