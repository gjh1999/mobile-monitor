# B0 六组故障样例

- 版本：`lanxi.v0-draft.1`；与 [protocol-v0.md](protocol-v0.md)、[fixtures.json](fixtures.json) 配套。
- 每组从自己的初始夹具启动。初始夹具 `F0`：工作区 `workspace_W`、分支 `main`、文件流头部 40、路径 `p` 版本 7（`v7`，SHA-256 `a47bd93f…`）、A 持有 `lease-A-17`（`fencing_token 17`，`expires_at 1795350030`）、B 的文件游标 40。时间 `t0 = 1795350000`。
- 每例的请求与响应只列与本例有关的步骤；对象上传、事件拉取、ACK 的通用格式见 [protocol-v0.md](protocol-v0.md)。
- “两端”指本机写入端 A 与接收端 B。服务器状态另列。
- 时间戳只用于样例；判定只看版本、序号、游标、回执和字节哈希。

## 汇总

| 组 | 注入 | 预期服务器持久结果 | ACK 判定 |
|---|---|---|---|
| G1 | 对象已落盘、事务未提交时停机；原 ID 原内容重试 | 恰一次提交：v8、事件 41、回执 | 重试前无事件；重试并应用后 ACK 41 |
| G2 | 事务提交后响应丢失；原请求重试 | 原回执，事件只增加一次 | 应用事件 41 后 ACK 41 |
| G3 | 同 ID 换字节或基线 | 409 拒绝，原回执/版本/事件不变 | 无新事件；按已应用序号 ACK |
| G4 | 换主后旧租约提交新 ID | 403 拒绝，版本/事件不变 | 无新事件；ACK 40 为空操作 |
| G5 | B 替换目标或保存冲突副本写盘失败 | A 版本可读；B 游标停 40 | 失败期间禁止 ACK 41；恢复核对后 ACK 41 |
| G6 | 历史清理后从旧游标补拉 | 410 + 固定快照；后续事件可拉 | 快照对账后 ACK 42，应用 43 后 ACK 43 |

另见文末补充样例：S1（墓碑路径重建与按类型对象检查）、S2（同一设备重新取得租约后的新旧代次）。

---

## G1 · 对象已落盘，版本事务尚未提交时停机（同 ID 同内容重试）

**对应架构行**：“对象已落盘，版本事务尚未提交时停机 / 重启后 p 仍为 7，文件流仍到 40，op-1 无成功回执 / A 保留原操作与内容，用原 ID 重试”。

### 起点与注入

1. A 在本机已生成 `v8` 内容，并在 SQLite 待传队列持久化 `op-1`（`base_version 7`，`sha256 0be5ed72…`，`size 39`，租约 `lease-A-17/17`）。
2. A 上传对象，服务端持久化成功。
3. A 提交 `op-1`；服务端在对象落盘之后、版本事务提交之前停止（进程被杀或断电）。本次请求没有响应。

### 请求与响应

**1）上传对象（首次）**

```http
PUT /api/v1/workspaces/workspace_W/objects/0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263
Authorization: Bearer <device-A-token>
Content-Type: application/octet-stream
Content-Length: 39

B0 fixture: path p version 8 from op-1
```

```json
{
  "sha256": "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
  "size": 39,
  "status": "created",
  "durable": true
}
```

**2）提交 `op-1`（注入点）**

```http
POST /api/v1/workspaces/workspace_W/files/operations
Authorization: Bearer <device-A-token>
Content-Type: application/json
```

```json
{
  "operation_id": "op-1",
  "branch": "main",
  "lease": {
    "lease_id": "lease-A-17",
    "fencing_token": 17
  },
  "operation": {
    "type": "file.updated",
    "path": "p",
    "base_version": 7,
    "sha256": "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
    "size": 39
  }
}
```

预期：无响应（连接中断或服务停止）。本事务未提交，因此没有回执、没有版本 8、没有事件 41。

**3）服务端重启后的查询（t0+5）**

```http
GET /api/v1/workspaces/workspace_W/operations/op-1
```

```json
{
  "error": {
    "code": "receipt_not_found",
    "message": "No committed receipt for operation op-1.",
    "retryable": false,
    "workspace_id": "workspace_W",
    "details": {}
  }
}
```

```http
GET /api/v1/workspaces/workspace_W/events?stream=files&after_seq=40
```

```json
{
  "workspace_id": "workspace_W",
  "stream": "files",
  "after_seq": 40,
  "head_seq": 40,
  "events": [],
  "has_more": false
}
```

```http
GET /api/v1/workspaces/workspace_W/manifest
```

```json
{
  "workspace_id": "workspace_W",
  "branch": "main",
  "snapshot_id": "snap_W_40",
  "snapshot_seq": 40,
  "head_seq": 40,
  "retention_until": 1795393205,
  "entries": [
    {
      "path": "p",
      "version": 7,
      "sha256": "a47bd93f1a8d1db41397fdc3afa6c48f90d79dc68de5e928232b3644c88bb10a",
      "size": 29,
      "deleted": false
    },
    {
      "path": "q",
      "version": 2,
      "sha256": null,
      "size": 0,
      "deleted": true
    }
  ],
  "next_cursor": null
}
```

```http
GET /api/v1/workspaces/workspace_W/objects/0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263
```

预期 200，返回 `v8` 字节。对象已落盘但尚未被引用，服务端清理前仍可读取。

**4）A 重启后用原 ID 原内容重试（t0+8）**

A 的待传队列保留 `op-1`。先重传对象（返回 200 `existing`），再提交相同请求。此时 A 的租约仍在 `expires_at 1795350030` 之前，有效。

```json
{
  "operation_id": "op-1",
  "replayed": false,
  "receipt": {
    "workspace_id": "workspace_W",
    "operation_id": "op-1",
    "device_id": "device_A",
    "branch": "main",
    "request_digest": "221e52ff77c6279f1050f1e26b0642f387370c244e3086eb664d4b278c7ebd59",
    "status": "committed",
    "result": {
      "path": "p",
      "base_version": 7,
      "new_version": 8,
      "sha256": "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
      "size": 39,
      "deleted": false
    },
    "event_id": "evt_W_files_41",
    "stream": "files",
    "seq": 41,
    "committed_at": 1795350008
  }
}
```

**5）B 从 40 补拉（t0+9）**

```http
GET /api/v1/workspaces/workspace_W/events?stream=files&after_seq=40
```

```json
{
  "workspace_id": "workspace_W",
  "stream": "files",
  "after_seq": 40,
  "head_seq": 41,
  "events": [
    {
      "event_id": "evt_W_files_41",
      "workspace_id": "workspace_W",
      "stream": "files",
      "seq": 41,
      "device_id": "device_A",
      "event_type": "file.updated",
      "path": "p",
      "base_version": 7,
      "new_version": 8,
      "sha256": "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
      "size": 39,
      "timestamp": 1795350008
    }
  ],
  "has_more": false
}
```

### 两端变更

| 端 | 注入后、重试前 | 重试提交并应用后 |
|---|---|---|
| A | 本机 `p` 为 `v8`（`0be5ed72…`）；待传队列有 `op-1`；租约仍有效 | 收到回执并核对摘要后结束 `op-1`；本机文件不变 |
| B | `p` 为 `v7`（`a47bd93f…`）；文件游标 40；无事件 41 | 下载 `v8`、校验并应用；游标与路径基线在一个 SQLite 事务更新到 41/v8 |
| 服务器 | `p` 版本 7、文件流 40、无 `op-1` 回执；存在未引用对象 `0be5…` | `p` 版本 8、事件 41、`op-1` 回执，同一事务；对象转为已引用 |

### 重启后的可见状态

| 观察点 | 查询 | 预期 |
|---|---|---|
| 服务器（首次崩溃后） | `GET /operations/op-1` | 404 `receipt_not_found` |
| 服务器（首次崩溃后） | `GET /events?after_seq=40` | `head_seq 40`，事件为空 |
| 服务器（首次崩溃后） | `GET /manifest` | `snapshot_seq 40`，`p` 版本 7 |
| 服务器（首次崩溃后） | `GET /objects/0be5…` | 200，未引用对象仍在 |
| A（进程重启后） | 本机 SQLite 待传队列 | `op-1` 仍在；本机 `p` 哈希 `0be5…` |
| B（进程重启后） | 本机游标与文件 | 游标 40；`p` 哈希 `a47b…` |
| 服务器（重试提交后再重启） | 三个查询 | 回执、版本 8、事件 41 均仍在；重复重启不改变 |

### ACK 判定

| 时点 | B 游标 | 允许发送 | 禁止发送 | 依据 |
|---|---|---|---|---|
| 崩溃窗口 | 40 | ACK 40（返回 200，`advanced:false`，空操作） | ACK 41 | 事件 41 尚不存在 |
| 重试提交后、B 应用前 | 40 | ACK 40（空操作） | ACK 41 | 本机尚未持久化目标字节 |
| B 应用并持久化后 | 41 | ACK 41 | ACK 42（超前） | 结果与游标已落盘 |

### 断言

- 重试后文件流只增加一次事件（41）；`GET /operations/op-1` 返回同一回执，`committed_at` 与重试时间一致地反映首次成功提交。
- 服务端再次重启后，回执、版本 8、事件 41 仍然存在；未引用对象不参与版本判定。
- A 必须以原 ID、原内容、原摘要重试；不得为新内容生成新 ID 后跳过 `base_version` 复核。
- B 在应用前后都不得发送 ACK 41；测试记录 ACK 请求列表，断言失败期间没有 41。

### 边界（本样例未覆盖）

若停机时间超过租约有效期（`t0+30`），重试会先得到 403 `lease_expired`。A 必须续租或重新取得写权，确认 `p` 仍为 7 后再用原 ID 重试；若期间有新写入者改变了 `p`，转入对账。

---

## G2 · 事务已提交，成功响应丢失（原请求重试）

**对应架构行**：“事务已提交，成功响应丢失；原请求重试 / 同一回执、版本 8、事件 41；事件总数只增加一次 / A 核对回执后结束该待传项；B 可以补拉”。

### 起点与注入

夹具 `F0`。A 上传 `v8` 对象成功，提交 `op-1`；服务端完成事务提交（版本 8、事件 41、回执）后，响应或连接丢失，A 没有收到结果。B 的 WebSocket 通知也丢失，游标仍为 40。

### 请求与响应

**1）事务已提交但响应丢失后，A 用只读接口确认（t0+2）**

```http
GET /api/v1/workspaces/workspace_W/operations/op-1
```

```json
{
  "workspace_id": "workspace_W",
  "operation_id": "op-1",
  "device_id": "device_A",
  "branch": "main",
  "request_digest": "221e52ff77c6279f1050f1e26b0642f387370c244e3086eb664d4b278c7ebd59",
  "status": "committed",
  "result": {
    "path": "p",
    "base_version": 7,
    "new_version": 8,
    "sha256": "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
    "size": 39,
    "deleted": false
  },
  "event_id": "evt_W_files_41",
  "stream": "files",
  "seq": 41,
  "committed_at": 1795350000
}
```

**2）A 仍按原 ID 重试原请求**（也可以直接使用上一步的回执结束待传项）

```http
POST /api/v1/workspaces/workspace_W/files/operations
```

```json
{
  "operation_id": "op-1",
  "replayed": true,
  "receipt": {
    "workspace_id": "workspace_W",
    "operation_id": "op-1",
    "device_id": "device_A",
    "branch": "main",
    "request_digest": "221e52ff77c6279f1050f1e26b0642f387370c244e3086eb664d4b278c7ebd59",
    "status": "committed",
    "result": {
      "path": "p",
      "base_version": 7,
      "new_version": 8,
      "sha256": "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
      "size": 39,
      "deleted": false
    },
    "event_id": "evt_W_files_41",
    "stream": "files",
    "seq": 41,
    "committed_at": 1795350000
  }
}
```

**3）B 补拉并应用**

`GET /events?after_seq=40` 返回事件 41（内容同 G1 第 5 步，时间戳 `1795350000`）；`GET /objects/0be5…` 返回 200。B 应用后 ACK 41：

```http
POST /api/v1/workspaces/workspace_W/ack
```

```json
{
  "stream": "files",
  "last_ack_seq": 41
}
```

```json
{
  "stream": "files",
  "previous_ack_seq": 40,
  "last_ack_seq": 41,
  "advanced": true,
  "head_seq": 41
}
```

### 两端变更

| 端 | 注入后 | 恢复后 |
|---|---|---|
| A | 本机 `p` 为 `v8`；待传队列有 `op-1`；未收到回执 | 查询或重试得到同一回执；核对摘要后结束 `op-1` |
| B | 通知丢失，`p` 为 `v7`，游标 40 | 补拉事件 41，应用 `v8`，游标 41，ACK 41 |
| 服务器 | 已提交：`p` 版本 8、事件 41、回执 | 重试不新增版本、事件或回执 |

### 重启后的可见状态

| 观察点 | 查询 | 预期 |
|---|---|---|
| 服务器重启后 | `GET /operations/op-1` | 200，原回执 |
| 服务器重启后 | `GET /manifest` | `p` 版本 8，`snapshot_seq 41` |
| 服务器重启后 | `GET /events?after_seq=40` | 事件 41，`head_seq 41` |
| A 重启后 | 本机待传队列 | `op-1` 仍在，直到回执被核对 |
| B 重启后 | 本机游标 | 若未应用仍为 40；再次补拉结果相同 |

### ACK 判定

| 时点 | B 游标 | 允许 | 禁止 | 依据 |
|---|---|---|---|---|
| 重试前后 | 40 | ACK 40（空操作） | ACK 41 | 事件 41 尚未在本机持久化 |
| 应用并持久化后 | 41 | ACK 41 | 重复通知再次执行 | 事件按 `(stream, seq)` 去重 |
| 再次收到事件 41 | 41 | 忽略重复事件 | 再次下载/替换/ACK 造成重复 | 至少一次语义 |

### 断言

- 服务端事件总数只从 40 增加到 41；重试与回执查询都不增加序号。
- 重试响应 `replayed = true`，回执的 `committed_at`、`event_id`、`result` 与首次提交一致。
- **幂等重放先于租约校验**：即使 A 在租约过期后重试 `op-1`，只要摘要一致，也返回原回执（200），不返回 `lease_expired`。该条是 G2 与 G4 的关键区别，B1 需单独断言。
- B 在首次应用前不得 ACK 41；重复通知不得造成第二次文件替换。

---

## G3 · 同 ID 不同内容（用 `op-1` 换另一组字节或基线）

**对应架构行**：“用 op-1 换另一组字节或基线 / 拒绝请求，保留原回执、版本和清单 / 明确显示失败，保留分叉供对账”。

### 起点与注入

G3 从“`op-1` 已成功提交”的状态开始：`p` 版本 8、事件 41、回执摘要 `221e52ff…`。测试端尝试把同一个 `op-1` 绑定到另一组内容：

- 变体 A：换 `alt` 字节（`sha256 6e680392…`，`size 40`），`base_version 7`。
- 变体 B：保留 `v8` 字节，但把 `base_version` 改为 8。

两种请求的规范化摘要都与原摘要不同（`ff533c35…`、`494acda2…`）。

### 请求与响应

```http
POST /api/v1/workspaces/workspace_W/files/operations
```

```json
{
  "operation_id": "op-1",
  "branch": "main",
  "lease": {
    "lease_id": "lease-A-17",
    "fencing_token": 17
  },
  "operation": {
    "type": "file.updated",
    "path": "p",
    "base_version": 7,
    "sha256": "6e680392b82f13fb3d63b808e5ff5596665fdfb3f79fc7164279deb82da40025",
    "size": 40
  }
}
```

```json
{
  "error": {
    "code": "operation_id_conflict",
    "message": "operation_id op-1 is already bound to a different request.",
    "retryable": false,
    "workspace_id": "workspace_W",
    "details": {
      "operation_id": "op-1",
      "existing_request_digest": "221e52ff77c6279f1050f1e26b0642f387370c244e3086eb664d4b278c7ebd59",
      "submitted_request_digest": "ff533c3520a7dc2fb260e512b603ef115ed2d2eb31ec99d6c43123d0090002eb",
      "receipt": {
        "operation_id": "op-1",
        "status": "committed",
        "result": {
          "path": "p",
          "base_version": 7,
          "new_version": 8,
          "sha256": "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
          "size": 39,
          "deleted": false
        },
        "stream": "files",
        "seq": 41
      }
    }
  }
}
```

变体 B 返回同一 `code`，`submitted_request_digest` 为 `494acda2…`，原回执与版本不变。

另：**新**操作 ID 携带过期基点返回 409 `base_version_mismatch`，结构见 `protocol-v0.md` 5.5；两者不可混用为同一错误码。

### 两端变更

| 端 | 变更 |
|---|---|
| A | 本机可能持有 `alt` 内容或错误基点记录；服务器拒绝后不得覆盖 `p`；保留分叉并与原回执结果对账，明确显示失败 |
| B | 不受该拒绝影响；按自身游标拉取并应用既有事件 41（若尚未应用） |
| 服务器 | `p` 版本 8、事件流 41、原回执摘要与结果全部不变；不新增事件 |

### 重启后的可见状态

| 观察点 | 查询 | 预期 |
|---|---|---|
| 服务器重启后 | `GET /operations/op-1` | 原回执，摘要 `221e52ff…` |
| 服务器重启后 | `GET /manifest` | `p` 版本 8，哈希 `0be5…` |
| 服务器重启后 | `GET /events?after_seq=40` | 仅事件 41；没有新事件 |
| A 重启后 | 本机分叉记录 | 保留；界面显示待解决；不自动重放不同内容 |
| B 重启后 | 本机游标 | 若此前已应用为 41；否则 40，补拉结果不变 |

### ACK 判定

| 情形 | B 的 ACK |
|---|---|
| B 尚未应用事件 41 | 维持 40；ACK 40 为空操作 |
| B 已应用事件 41 | ACK 41 |
| 任何情形 | 不会因 G3 的拒绝而产生可 ACK 的新事件 |

### 断言

- 拒绝响应包含原摘要与原回执摘要结果；服务器版本、事件数、清单不变。
- 同一 ID、同一基线但不同字节；同一 ID、同一字节但不同基线，均被识别为摘要不同。
- A1 不得通过“换新 ID 重试同一分叉”绕过对账；新 ID 携带过期基点会被 `base_version_mismatch` 拒绝。
- C1 显示“同一操作 ID 已有不同内容”的待核对状态，不显示为网络失败。

---

## G4 · 换主后 A 带旧租约提交新 ID（过期租约）

**对应架构行**：“换主后 A 带旧租约提交新 ID / 新写入被拒，版本和事件数不变 / 旧端保留本地修改，提示对账”。

### 起点与注入

夹具 `F0`。A 的租约在 `t0+30` 到期且期间没有提交（文件流仍 40，`p` 仍 7）。B 在 `t0+35` 取得写权：

```http
POST /api/v1/workspaces/workspace_W/lease/acquire
Authorization: Bearer <device-B-token>
Content-Type: application/json
```

```json
{
  "branch": "main",
  "ttl_seconds": 30
}
```

```json
{
  "workspace_id": "workspace_W",
  "lease_id": "lease-B-18",
  "device_id": "device_B",
  "fencing_token": 18,
  "expires_at": 1795350065,
  "renew_after_seconds": 5,
  "stream_heads": {
    "files": 40
  }
}
```

A 在 `t0+36` 用旧租约提交新操作 `op-4`（本机 `stale` 内容，基点 7）。

### 请求与响应

```http
POST /api/v1/workspaces/workspace_W/files/operations
Authorization: Bearer <device-A-token>
```

```json
{
  "operation_id": "op-4",
  "branch": "main",
  "lease": {
    "lease_id": "lease-A-17",
    "fencing_token": 17
  },
  "operation": {
    "type": "file.updated",
    "path": "p",
    "base_version": 7,
    "sha256": "f06b09c2091de4cfc4af2326feeaa2747714cf79eb88584f93a415b0ccb9030c",
    "size": 37
  }
}
```

```json
{
  "error": {
    "code": "lease_fenced",
    "message": "Fencing token 17 is no longer current for workspace_W.",
    "retryable": false,
    "workspace_id": "workspace_W",
    "details": {
      "submitted": {
        "lease_id": "lease-A-17",
        "fencing_token": 17
      },
      "current": {
        "lease_id": "lease-B-18",
        "device_id": "device_B",
        "fencing_token": 18,
        "expires_at": 1795350065
      }
    }
  }
}
```

变体：租约已过期但无人取得时，新写入返回 403 `lease_expired`（`details.expired_at` 给出过期时刻）；A 可以重新取得写权后重试。

### 两端变更

| 端 | 变更 |
|---|---|
| A | 本机 `p` 为 `stale` 内容（哈希 `f06b09c2…`）；待传队列保留 `op-4`；不得因 403 删除或自动改写本地文件 |
| B | 取得 `lease-B-18`，成为唯一写入者；文件游标仍 40；未提交新事件 |
| 服务器 | `p` 版本 7、文件流 40、无 `op-4` 回执；`fencing_token` 为 18；版本与事件数不变 |

### 重启后的可见状态

| 观察点 | 查询/操作 | 预期 |
|---|---|---|
| 服务器重启后 | B 续租 `lease-B-18/18` | 200，代次仍为 18，`expires_at` 前移 |
| 服务器重启后 | A 续租 `lease-A-17/17` | 403 `lease_fenced` |
| 服务器重启后 | A 重新取得写权 | 409 `lease_held`，附 B 的租约信息 |
| 服务器重启后 | `GET /events?after_seq=40` | 空，`head_seq 40` |
| A 重启后 | 本机待传队列 | `op-4` 仍在；界面显示对账，不自动发送 |
| B 重启后 | 本机游标 | 40 |

### ACK 判定

| 时点 | B 的 ACK |
|---|---|
| 拒写后 | 无新事件可确认；ACK 40 返回 200、`advanced:false`（空操作） |
| B 自己后续提交新事件 | B 在本机持久化提交结果后，可将自身游标推进并 ACK 新序号；其他读取设备各自应用后 ACK |
| A 恢复写权并提交成功后 | 由接收端应用后 ACK 新序号；A 不为自己提交的事件发送 ACK |

### 断言

- 旧 `fencing_token` 永不接受新写入；代次只在所有权变更时递增，续租不递增。
- 拒绝不改变版本、事件、清单与回执；重启后租约持有者与代次保持不变。
- A 保留本地修改和待传任务；恢复写权并复核当前 `p` 版本后，才可用原 ID（若内容与基点未变）或新 ID（若基点已变）提交。
- B1 需断言：A 的幂等重放 `op-1`（已提交）与 A 的旧租约新写入 `op-4`（未提交）结果不同——前者 200 原回执，后者 403。

---

## G5 · B 写 `p` 或保存冲突副本时失败（目标写盘失败）

**对应架构行**：“B 写 p 或保存冲突副本时失败 / A 的已提交版本仍可读，B 的 ACK 停在 40 / 本机保留应用记录；恢复写盘后核对实际字节，再提交基线和连续游标”。

### 起点与注入

夹具 `F0`。A 在 `t0` 提交 `op-1`（`p` 版本 8、事件 41）。B 离线或通知丢失，游标 40。B 在 `t0+1` 拉取事件并下载对象，校验 `v8` 哈希通过；在替换本机 `p` 前，B 已把应用记录持久化到 SQLite。替换或保存冲突副本时写盘失败（如磁盘满 `ENOSPC`、占用 `EBUSY`、权限 `EACCES`）。

### 请求与响应

**1）B 拉取事件**

```http
GET /api/v1/workspaces/workspace_W/events?stream=files&after_seq=40
```

响应为事件 41（`sha256 0be5…`，`base_version 7`，`new_version 8`），`head_seq 41`。

**2）B 下载并校验对象**

```http
GET /api/v1/workspaces/workspace_W/objects/0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263
```

返回 200，39 字节。B 重算 SHA-256 为 `0be5…`，校验通过。

**3）本机应用记录（落盘失败前已持久化）**

```json
{
  "application_id": "app_W_evt_W_files_41",
  "workspace_id": "workspace_W",
  "stream": "files",
  "event_id": "evt_W_files_41",
  "event_seq": 41,
  "path": "p",
  "expected_base": {
    "exists": true,
    "version": 7,
    "sha256": "a47bd93f1a8d1db41397fdc3afa6c48f90d79dc68de5e928232b3644c88bb10a"
  },
  "target": {
    "exists": true,
    "version": 8,
    "sha256": "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
    "size": 39,
    "deleted": false
  },
  "phase": "PREPARED",
  "conflict": null
}
```

替换失败后：`phase` 保持 `PREPARED`，本机 `p` 仍为 `v7`，游标仍 40。**B 不发送 ACK 41。**

**4）失败后若尝试 ACK 40（空操作）**

```http
POST /api/v1/workspaces/workspace_W/ack
```

```json
{
  "stream": "files",
  "last_ack_seq": 40
}
```

```json
{
  "stream": "files",
  "previous_ack_seq": 40,
  "last_ack_seq": 40,
  "advanced": false,
  "head_seq": 41
}
```

**禁止发送** `"last_ack_seq": 41`：本机尚未持久化目标字节。服务端无法验证落盘，因此验收必须由客户端测试断言“失败期间无 ACK 41”。

**5）恢复写盘后**

B 释放空间或解除占用，重试应用成功。核对本机文件哈希为 `0be5…` 后，在同一 SQLite 事务写入路径基线 `v8`、事件结果与游标 41，再发送：

```json
{
  "stream": "files",
  "last_ack_seq": 41
}
```

```json
{
  "stream": "files",
  "previous_ack_seq": 40,
  "last_ack_seq": 41,
  "advanced": true,
  "head_seq": 41
}
```

### 两端变更

| 端 | 注入后 | 恢复后 |
|---|---|---|
| A | `p` 为 `v8` 的已提交版本；回执已持久化 | 不变 |
| B | `p` 仍 `v7`；应用记录 `PREPARED`；游标 40；无 ACK 41 | `p` 为 `v8`；路径基线/结果/游标一次性更新到 41；ACK 41 |
| 服务器 | `p` 版本 8、事件 41、`op-1` 回执；头部 41 | 不变；B 的游标从 40 前进到 41 |

### 重启后的可见状态

| 观察点 | 查询/观察 | 预期 |
|---|---|---|
| 服务器重启后 | `GET /objects/0be5…`、`GET /manifest` | A 的 `v8` 仍可读，版本 8 |
| B 重启后 | 本机 SQLite 应用记录 | `event_seq 41`、`phase PREPARED` 仍在 |
| B 重启后 | 本机文件哈希 | `a47b…`（`v7`），未被部分写入破坏 |
| B 重启后 | `GET /events?after_seq=40` | 再次返回事件 41；按 seq 去重，不重复替换 |
| 恢复并 ACK 后再重启 | B 本机游标 | 41；文件哈希 `0be5…`；不会重新应用 41 |

三种重启分支：

| 重启时本机实际状态 | 处理 |
|---|---|
| 文件已是 `0be5…`（替换完成后、写游标前崩溃） | 补记事件结果与基线，游标 41，再 ACK 41；不重新下载 |
| 文件仍是 `a47b…` | 重试应用；成功并校验后提交游标与 ACK |
| 第三种内容（编辑器并发写入） | 保存本机内容与远端版本（或删除记录），登记冲突；两侧持久化后可按协议 ACK 并显示待解决；保存冲突副本也失败时继续停在 40 |

### ACK 判定

| 状态 | 允许的 ACK | 禁止的 ACK | 依据 |
|---|---|---|---|
| 替换/冲突副本写盘失败 | ACK 40（空操作） | ACK 41 | 目标或冲突任一侧未持久化 |
| 文件已在目标版本、记录未提交 | 无（先补记游标） | ACK 41 | 本机事务尚未包含结果与游标 |
| 路径基线、结果、游标已持久化 | ACK 41 | ACK > 41 | 落盘后自证 |
| 冲突两侧均已持久化 | 可 ACK 41（界面仍显示待解决） | 无 | 4.6 节“可确认收件” |

### 断言

- 注入写盘失败后，B 的游标仍为 40；`GET events` 可重复返回事件 41，B 不跳过该事件。
- 重启后应用记录仍在；文件字节未被部分替换污染；恢复后最终哈希为 `0be5…`。
- 客户端测试记录 ACK 请求：失败到恢复前没有 `last_ack_seq = 41`。
- 另测“保存冲突副本失败”分支：本机修改同时存在、远端版本无法落盘时，同样不得 ACK 41。

---

## G6 · 历史对象已清理，B 从旧游标补拉

**对应架构行**：“历史对象已清理，B 从旧游标补拉 / 返回 410 和固定快照入口；对账期间的新事件仍可取回 / 保留待传任务，核对完快照全部路径后登记快照游标，再接新事件”。

### 起点与注入

1. 夹具 `F0`。A 在 `t0` 提交 `op-1`：`p` 版本 8、事件 41。B 一直离线，游标 40。
2. A 在 `t0+100` 提交 `op-2`（`base_version 8`，`v9`）：`p` 版本 9、事件 42。
3. 服务端在 `t0+120` 固定快照 `snap_W_42`（`snapshot_seq 42`，`retention_until 1795354440`）。
4. 服务端在 `t0+130` 的清理中回收未被保留快照引用的对象 `0be5…`（`v8`），并清理已由快照覆盖的 41、42 事件明细。从游标 40 补拉所需的 41、42 事件已无法按事件重放。
5. B 在 `t0+131` 重新上线，从游标 40 补拉。

### 请求与响应

**1）从旧游标补拉 → 410**

```http
GET /api/v1/workspaces/workspace_W/events?stream=files&after_seq=40
Authorization: Bearer <device-B-token>
```

```json
{
  "error": {
    "code": "history_expired",
    "message": "Events after 40 can no longer be replayed from retained history.",
    "retryable": false,
    "workspace_id": "workspace_W",
    "details": {
      "stream": "files",
      "after_seq": 40,
      "head_seq": 42,
      "snapshot": {
        "snapshot_id": "snap_W_42",
        "snapshot_seq": 42,
        "retention_until": 1795354440,
        "manifest_url": "/api/v1/workspaces/workspace_W/manifest?snapshot_id=snap_W_42"
      }
    }
  }
}
```

**2）取固定快照清单**

```http
GET /api/v1/workspaces/workspace_W/manifest?snapshot_id=snap_W_42
```

```json
{
  "workspace_id": "workspace_W",
  "branch": "main",
  "snapshot_id": "snap_W_42",
  "snapshot_seq": 42,
  "head_seq": 42,
  "retention_until": 1795354440,
  "entries": [
    {
      "path": "p",
      "version": 9,
      "sha256": "f797a7d603f4faff75e71520cf00e209050216ee3eda929ddffa51021d1e5fdb",
      "size": 39,
      "deleted": false
    },
    {
      "path": "q",
      "version": 2,
      "sha256": null,
      "size": 0,
      "deleted": true
    }
  ],
  "next_cursor": null
}
```

`p` 的目标版本 9 直接引用 `v9` 对象；B 不需要历史对象 `0be5…`（`v8`）。`q` 的墓碑要求 B 确认本机不存在该路径。清单按路径排序并分页；本例一页返回。

**3）B 下载并对账**

```http
GET /api/v1/workspaces/workspace_W/objects/f797a7d603f4faff75e71520cf00e209050216ee3eda929ddffa51021d1e5fdb
```

返回 200，39 字节，校验哈希通过。B 的本机 `p` 仍与上次已应用基线一致（`v7`），无本地修改，因此替换为 `v9`；确认 `q` 不存在。全部路径核对并落盘后，在同一 SQLite 事务登记快照游标 42 与 `p` 基线 `v9`，发送：

```http
POST /api/v1/workspaces/workspace_W/ack
```

```json
{
  "stream": "files",
  "last_ack_seq": 42
}
```

```json
{
  "stream": "files",
  "previous_ack_seq": 40,
  "last_ack_seq": 42,
  "advanced": true,
  "head_seq": 42
}
```

**4）对账期间 A 提交新事件，B 接增量**

A 在 `t0+132` 提交 `op-3`（`base_version 9`，`v10`）：`p` 版本 10、事件 43（时间戳 `1795350132`）。B 完成后拉取：

```http
GET /api/v1/workspaces/workspace_W/events?stream=files&after_seq=42
```

```json
{
  "workspace_id": "workspace_W",
  "stream": "files",
  "after_seq": 42,
  "head_seq": 43,
  "events": [
    {
      "event_id": "evt_W_files_43",
      "workspace_id": "workspace_W",
      "stream": "files",
      "seq": 43,
      "device_id": "device_A",
      "event_type": "file.updated",
      "path": "p",
      "base_version": 9,
      "new_version": 10,
      "sha256": "be033d69fa67e65e6f11d9bebaaea4136574847e4355f22bb528edc81b238f7b",
      "size": 40,
      "timestamp": 1795350132
    }
  ],
  "has_more": false
}
```

B 下载 `v10`、校验并应用，持久化游标 43 后 ACK 43。

### 两端变更

| 端 | 变更 |
|---|---|
| A | 依次提交 `op-1`（v8/41）、`op-2`（v9/42）、`op-3`（v10/43）；本机 `p` 最终 `v10` |
| B | 从 `p` v7、游标 40 转为快照对账：`p` v9、游标 42；随后应用事件 43：`p` v10、游标 43 |
| 服务器 | 头部最终 43；`snap_W_42` 保留 `v9` 对象；事件 41、42 明细已清理；`v8` 对象被回收；事件 43 可补拉 |

### 重启后的可见状态

| 观察点 | 查询/观察 | 预期 |
|---|---|---|
| 服务器重启后 | `GET /events?after_seq=40` | 仍 410，`snapshot_seq 42 >= 40` |
| 服务器重启后 | `GET /manifest?snapshot_id=snap_W_42` | 200；`p` v9、`q` 墓碑；`head_seq` 至少 42 |
| 服务器重启后 | `GET /objects/0be5…` | 410 `object_expired`，附快照入口 |
| 服务器重启后 | `GET /events?after_seq=42` | 事件 43（若已提交） |
| B 重启时尚未完成对账 | 本机快照对账记录 | 保留 `snapshot_id/snapshot_seq` 与已核对路径；游标仍 40；不 ACK |
| B 重启时已完成 ACK 42 | 本机游标 | 42；继续从 43 拉取 |
| A 重启后 | 本机回执 | `op-1`、`op-2`、`op-3` 回执均可查 |

### ACK 判定

| 时点 | B 的 ACK | 依据 |
|---|---|---|
| 收到 410 后、快照核对完成前 | 维持 40；**不得 ACK 41/42** | 未对账，事件 41/42 的对象已不可取 |
| 快照全部路径核对并落盘后 | ACK 42 | 快照即截至 42 的一致视图；ACK 42 等价确认该段 |
| 应用事件 43 并持久化后 | ACK 43 | 增量事件已完整处理 |
| 快照在完成前过期 | 不 ACK；重新取快照 | 保留本地修改与待传任务 |

### 断言

- 410 的 `snapshot.snapshot_seq` 不小于 `after_seq`；客户端拒绝更旧快照。
- 清单包含 `p` v9 与 `q` 墓碑；B 不尝试下载已清理的 `v8` 对象。
- 对账期间提交的事件 43 在 `after_seq=42` 时可取回，且不要求重新取快照。
- B 的 ACK 序列为 `40 → 42 → 43`，没有 41；最终文件哈希 `be03…`（v10），游标 43。
- 服务端事件总数只增加三次（41、42、43）；清理不改变已提交事件序号。

### 边界（本样例未覆盖）

- B 若有本地修改或待传任务：快照对账时保留双方内容并登记冲突，不得被快照覆盖；完成前不 ACK。
- 快照过期：返回 410 `snapshot_expired`，客户端保留本地改动，重新取新快照；新快照的 `snapshot_seq` 必须不小于旧游标。
- 仅对象过期而事件仍可拉取时，客户端下载对象得到 410 `object_expired`，处理方式与 `history_expired` 相同，转入快照对账。

---

## 补充样例（负责人 2026-12-02 退修裁决）

六个主故障组保持 G1–G6 编号。以下两组按负责人裁决补充：S1 覆盖墓碑路径同名重建与按操作类型校验对象；S2 覆盖同一设备重新取得租约后的新旧代次。每组仍从自己的初始夹具启动。

### S1 · 墓碑路径同名重建（`q@2 → q@3`；旧基点 0 被拒）

**夹具**：`F0` 变体。`q` 的墓碑版本为 2（`deleted: true`），`p` 版本 7，文件流头部 40。`q` 的重建内容为 `q3`：

| 键 | 内容（JSON 字符串转义） | 大小 | SHA-256 |
|---|---|---:|---|
| `q3` | `"B0 fixture: path q version 3 recreated\n"` | 39 | `92e73c1572e76f85abfea06fa713b3449d115e204d3fcdd52c97bef9c0e24528` |

**1）旧规则基点 0 被拒，不产生事件**

```http
POST /api/v1/workspaces/workspace_W/files/operations
```

```json
{
  "operation_id": "op-6",
  "branch": "main",
  "lease": {
    "lease_id": "lease-A-17",
    "fencing_token": 17
  },
  "operation": {
    "type": "file.created",
    "path": "q",
    "base_version": 0,
    "sha256": "92e73c1572e76f85abfea06fa713b3449d115e204d3fcdd52c97bef9c0e24528",
    "size": 39
  }
}
```

```json
{
  "error": {
    "code": "base_version_mismatch",
    "message": "Path q is deleted at version 2; base_version 0 does not match the tombstone version.",
    "retryable": false,
    "workspace_id": "workspace_W",
    "details": {
      "operation_id": "op-6",
      "path": "q",
      "submitted_base_version": 0,
      "current": {
        "version": 2,
        "sha256": null,
        "size": 0,
        "deleted": true
      }
    }
  }
}
```

拒绝后文件流头部仍为 40，事件数为 0（尚无新事件）。失败请求不绑定 `op-6`；可以修正基点后重试。

**2）正确基点 2：`q@2 → q@3` 成功**

```json
{
  "operation_id": "op-5",
  "branch": "main",
  "lease": {
    "lease_id": "lease-A-17",
    "fencing_token": 17
  },
  "operation": {
    "type": "file.created",
    "path": "q",
    "base_version": 2,
    "sha256": "92e73c1572e76f85abfea06fa713b3449d115e204d3fcdd52c97bef9c0e24528",
    "size": 39
  }
}
```

```json
{
  "operation_id": "op-5",
  "replayed": false,
  "receipt": {
    "workspace_id": "workspace_W",
    "operation_id": "op-5",
    "device_id": "device_A",
    "branch": "main",
    "request_digest": "dd7fa64adca8541e816ef662d2c1590a11eb1aadfc6890e5603725f913c49abe",
    "status": "committed",
    "result": {
      "path": "q",
      "base_version": 2,
      "new_version": 3,
      "sha256": "92e73c1572e76f85abfea06fa713b3449d115e204d3fcdd52c97bef9c0e24528",
      "size": 39,
      "deleted": false
    },
    "event_id": "evt_W_files_41",
    "stream": "files",
    "seq": 41,
    "committed_at": 1795350002
  }
}
```

事件 41：

```json
{
  "event_id": "evt_W_files_41",
  "workspace_id": "workspace_W",
  "stream": "files",
  "seq": 41,
  "device_id": "device_A",
  "event_type": "file.created",
  "path": "q",
  "base_version": 2,
  "new_version": 3,
  "sha256": "92e73c1572e76f85abfea06fa713b3449d115e204d3fcdd52c97bef9c0e24528",
  "size": 39,
  "deleted": false,
  "timestamp": 1795350002
}
```

**3）纯删除不要求内容对象**

`op-9` 删除 `q@3`，请求体不含 `sha256`/`size`；服务端跳过对象就绪检查，不产生 `object_missing`。提交后 `q` 为版本 4 墓碑，事件 42：

```json
{
  "operation_id": "op-9",
  "branch": "main",
  "lease": {
    "lease_id": "lease-A-17",
    "fencing_token": 17
  },
  "operation": {
    "type": "file.deleted",
    "path": "q",
    "base_version": 3
  }
}
```

```json
{
  "operation_id": "op-9",
  "replayed": false,
  "receipt": {
    "workspace_id": "workspace_W",
    "operation_id": "op-9",
    "device_id": "device_A",
    "branch": "main",
    "request_digest": "eea598ae22c6576b9fc29291cbde59b0b757975e6067dd724b5481741ff0a447",
    "status": "committed",
    "result": {
      "path": "q",
      "base_version": 3,
      "new_version": 4,
      "sha256": null,
      "size": 0,
      "deleted": true
    },
    "event_id": "evt_W_files_42",
    "stream": "files",
    "seq": 42,
    "committed_at": 1795350003
  }
}
```

事件 42：

```json
{
  "event_id": "evt_W_files_42",
  "workspace_id": "workspace_W",
  "stream": "files",
  "seq": 42,
  "device_id": "device_A",
  "event_type": "file.deleted",
  "path": "q",
  "base_version": 3,
  "new_version": 4,
  "sha256": null,
  "size": 0,
  "deleted": true,
  "timestamp": 1795350003
}
```

**两端变更**

| 端 | 变更 |
|---|---|
| A | 本机先持有 `q3` 内容，提交 `op-5` 后结束；随后提交 `op-9` 删除意图；`op-6` 失败记录保留为对账样本 |
| B | 从游标 40 拉取事件 41、42；下载 `q3` 对象，应用创建后再应用删除；最终本机不存在 `q` |
| 服务器 | `q` 版本序列 2（墓碑）→ 3（活动）→ 4（墓碑）；事件 41、42；`op-5`、`op-9` 回执；`op-6` 无回执；版本不复用 |

**重启后的可见状态**

| 观察点 | 查询 | 预期 |
|---|---|---|
| 服务器重启后 | `GET /manifest` | `q` 版本 4、`deleted: true`；`p` 仍为版本 7 |
| 服务器重启后 | `GET /operations/op-5`、`op-9` | 回执存在；`op-6` 返回 404 |
| 服务器重启后 | `GET /events?after_seq=40` | 事件 41、42；`head_seq 42` |
| A 重启后 | 本机队列 | `op-6` 保留为失败项供对账，不自动改基线重发；`op-5`/`op-9` 已完成 |
| B 重启后 | 本机游标与文件 | 若已应用，游标 42 且 `q` 不存在；否则从 40 补拉 |

**ACK 判定**

| 时点 | B 的 ACK |
|---|---|
| 应用事件 41 后、应用 42 前 | 可 ACK 41 |
| 应用创建与删除并持久化后 | ACK 42；本机 `q` 不存在 |
| `op-6` 被拒后 | 无新事件，维持原游标 |

**断言**

- `file.created` 对墓碑路径的合法基线是墓碑版本（2），不是 0；`q` 重建后的版本是 3。
- 基点 0 返回 409 `base_version_mismatch`，`details.current.deleted = true`、`version = 2`；文件流头部和事件数不变。
- `file.deleted` 不带 `sha256`/`size` 仍能提交；对象就绪检查只适用于携带内容的操作；删除后事件 42 的 `sha256` 为 `null`、`deleted` 为 `true`。
- 版本不复用：清单中 `q` 的版本从 2 到 3 到 4，没有回到 0/1。

### S2 · 同一设备重新取得租约（旧租约迟到拒绝，新租约可提交）

**夹具**：`F0`。A 的 `lease-A-17/17` 在 `t0+30` 到期，期间没有提交（文件流仍 40，`p` 仍为 7）。A 在 `t0+31` 重新取得写权；即使设备仍是 `device_A`，也分配新 `lease_id` 与更大代次。

```json
{
  "branch": "main",
  "ttl_seconds": 30
}
```

```json
{
  "workspace_id": "workspace_W",
  "lease_id": "lease-A-19",
  "device_id": "device_A",
  "fencing_token": 19,
  "expires_at": 1795350061,
  "renew_after_seconds": 5,
  "stream_heads": {
    "files": 40
  }
}
```

服务端在 `t0+40` 重启。A 重启后先提交仍带旧租约的 `op-8`：

```json
{
  "operation_id": "op-8",
  "branch": "main",
  "lease": {
    "lease_id": "lease-A-17",
    "fencing_token": 17
  },
  "operation": {
    "type": "file.updated",
    "path": "p",
    "base_version": 7,
    "sha256": "f06b09c2091de4cfc4af2326feeaa2747714cf79eb88584f93a415b0ccb9030c",
    "size": 37
  }
}
```

```json
{
  "error": {
    "code": "lease_fenced",
    "message": "Fencing token 17 is no longer current for workspace_W.",
    "retryable": false,
    "workspace_id": "workspace_W",
    "details": {
      "submitted": {
        "lease_id": "lease-A-17",
        "fencing_token": 17
      },
      "current": {
        "lease_id": "lease-A-19",
        "device_id": "device_A",
        "fencing_token": 19,
        "expires_at": 1795350061
      }
    }
  }
}
```

随后用新租约提交 `op-7`：

```json
{
  "operation_id": "op-7",
  "branch": "main",
  "lease": {
    "lease_id": "lease-A-19",
    "fencing_token": 19
  },
  "operation": {
    "type": "file.updated",
    "path": "p",
    "base_version": 7,
    "sha256": "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
    "size": 39
  }
}
```

```json
{
  "operation_id": "op-7",
  "replayed": false,
  "receipt": {
    "workspace_id": "workspace_W",
    "operation_id": "op-7",
    "device_id": "device_A",
    "branch": "main",
    "request_digest": "bc15731870d212b4a8bb5109501f1fd2158e15d8f176e573f51127c2ca33259f",
    "status": "committed",
    "result": {
      "path": "p",
      "base_version": 7,
      "new_version": 8,
      "sha256": "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
      "size": 39,
      "deleted": false
    },
    "event_id": "evt_W_files_41",
    "stream": "files",
    "seq": 41,
    "committed_at": 1795350041
  }
}
```

**两端变更**

| 端 | 变更 |
|---|---|
| A | 旧租约 `A-17/17` 到期后取得 `A-19/19`；旧待传 `op-8` 被拒并保留为对账项；`op-7` 成功并结束 |
| B | 游标仍 40；事件 41 提交后补拉并应用 `v8` |
| 服务器 | 代次从 17 递增到 19（同一设备重新取得也算新取得）；`op-8` 无回执、无事件；`op-7` 回执、`p` 版本 8、事件 41 |

**重启后的可见状态**

| 观察点 | 操作/查询 | 预期 |
|---|---|---|
| 服务端重启后 | `lease/renew` 带 `lease-A-17/17` | 403 `lease_fenced` |
| 服务端重启后 | `lease/renew` 带 `lease-A-19/19` | 200，代次仍为 19 |
| 服务端重启后 | `GET /operations/op-7` | 原回执；`p` 版本 8 |
| 服务端再次重启后 | `GET /events?after_seq=40` | 仅事件 41；`op-8` 不产生事件 |
| A 重启后 | 本机队列 | `op-8` 保留为对账项；`op-7` 完成 |
| B 重启后 | 本机游标 | 应用事件 41 后为 41；否则 40 |

**ACK 判定**

| 时点 | B 的 ACK |
|---|---|
| 旧租约 `op-8` 被拒 | 无新事件，维持 40 |
| 应用事件 41 并持久化 | ACK 41 |
| 服务端再次重启 | 重复事件按 seq 去重，不重复 ACK 动作 |

**断言**

- 有效租约续租保留 `fencing_token`；释放或过期后，同一设备重新取得也分配新 `lease_id` 与更大的 `fencing_token`（17 → 19）。
- 旧租约迟到提交返回 403 `lease_fenced`，不产生版本或事件；重启后仍拒绝。
- 新租约提交成功，回执与事件在再次重启后仍可查；路径版本只增加一次。
- 客户端不得把 403 当作已同步；`op-8` 保留到对账。

## 通用复验查询

```powershell
# 回执
GET /api/v1/workspaces/workspace_W/operations/op-1

# 事件与头部
GET /api/v1/workspaces/workspace_W/events?stream=files&after_seq=40

# 固定快照
GET /api/v1/workspaces/workspace_W/manifest?snapshot_id=snap_W_42

# 对象
GET /api/v1/workspaces/workspace_W/objects/0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263
```

六组共用同一组内容字节与摘要；`verify-fixtures.cjs` 会重算并核对本文出现的所有哈希。
