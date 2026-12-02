# B0 P1 运行证据

每次 `scripts/run-postgres-tests.ps1` 在 `run-<时间戳>/` 下写入：

| 文件 | 内容 |
|---|---|
| `environment.txt` | Go/PostgreSQL 可执行路径、证据目录、开始时间与退出码 |
| `go-version.txt` | `go version` |
| `go-test.txt` | `go test ./... -count=1 -v` 完整输出 |
| `postgres-version.txt` | 实际测试实例的 `SELECT version()` |
| `g1-crash-before-commit.json` | G1 进程退出前后数据库状态、对象状态、地址与接收回执 |
| `g2-crash-after-commit.json` | G2 提交后停机、重启查询、重放与二次重启状态 |
| `g2-commit-replay-ack.json` | 同进程提交、重放、回执查询与 ACK 单调性 |
| `g3-operation-id-conflict.json` | 同 ID 换字节/换基线的 409 与摘要 |
| `g4-changeover.json` | 换主后旧租约拒写、新持有人提交 |
| `g5-no-ack-before-apply.json` | 未应用时不 ACK、应用后 ACK |
| `g6-history-expired-snapshot.json` | 清理后 410、固定快照、后续事件与 ACK |
| `s1-tombstone-recreate-delete.json` | 墓碑重建、旧基点拒绝、免对象删除 |
| `s2-same-device-reacquire-restart.json` | 同设备重新取得、旧租约拒绝、重启后回执 |
| `storage-exhausted.json` | 507 后既有文件仍可读，扩容后重试成功 |
| `rename-paths.json` | 重命名两条路径、目标墓碑重建与旧基点冲突 |
| `concurrent-sequence.json` | 并发提交的连续序号 |
| `concurrent-same-operation-id.json` | 同 ID 并发只提交一次 |
| `manifest-pagination-expiry.json` | 固定快照分页、同头复用、过期 410 |
| `replay-without-lease.json` | 已提交操作在释放租约后仍可重放 |
| `cross-process-upload-cleanup.json` | 独立 cleanup 与上传交叠；advisory lock 阻塞回收，上传对象仍可读且哈希一致 |
| `auth-branch.json` / `object-upload-download.json` | 认证、分支校验与对象接口 |
| `delivery-manifest.json` | 基线 SHA、变更/新增文件与 SHA-256 |
| `delivery-manifest.txt` | 同上，便于人工核对 |

`state` 字段直接来自 `store.DumpState`，包含 `workspace`、`streams`、`files`、`file_versions`、`objects`、`lease`、`receipts`、`events`、`cursors`、`snapshots`、`snapshot_entries`。证据中的令牌均为固定测试令牌，不含真实凭据。
