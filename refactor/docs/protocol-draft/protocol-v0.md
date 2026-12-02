# 澜汐跨端协议草案 v0

- 版本：`lanxi.v0-draft.1`（2026-12-02）
- 状态：草案，待 Codex 负责人定版。字段名、状态码与错误响应以本目录审定稿为准（架构 11 章）。
- 适用：P1 文件同步。A1（Rust 本机核心）、B1（Go 协调服务）、C1（桌面展示）共用。
- 不在本稿范围：会话事件、审批决定、正式设备交接 API（见 `handoff-p3.md` 的要求部分）。

## 1. 固定夹具

| 项 | 值 |
|---|---|
| 工作区 | `workspace_W` |
| 登记分支 | `main` |
| 文件流 | `files`，已提交序号 40（`head_seq = 40`） |
| 路径 | `p`，版本 7 |
| 已删除路径 | `q`，版本 2 的墓碑；两端均视为不存在 |
| 设备 A | `device_A`，持有 `lease-A-17`，`fencing_token = 17`，示例 `expires_at = 1795350030` |
| 设备 B | `device_B`，文件游标 `last_ack_seq = 40` |
| 基准时间 `t0` | `1795350000`（事件 41 的提交时间样例） |

夹具对象按内容寻址。下表的字节为 UTF-8、LF 换行，`sha256` 由真实字节计算；A1、B1、C1 必须使用同一组字节。

| 键 | 内容（JSON 字符串转义） | 大小 | SHA-256 |
|---|---|---:|---|
| `v7` | `"B0 fixture: path p version 7\n"` | 29 | `a47bd93f1a8d1db41397fdc3afa6c48f90d79dc68de5e928232b3644c88bb10a` |
| `v8`（`op-1`） | `"B0 fixture: path p version 8 from op-1\n"` | 39 | `0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263` |
| `alt` | `"B0 fixture: path p alt bytes under op-1\n"` | 40 | `6e680392b82f13fb3d63b808e5ff5596665fdfb3f79fc7164279deb82da40025` |
| `v9`（`op-2`） | `"B0 fixture: path p version 9 from op-2\n"` | 39 | `f797a7d603f4faff75e71520cf00e209050216ee3eda929ddffa51021d1e5fdb` |
| `v10`（`op-3`） | `"B0 fixture: path p version 10 from op-3\n"` | 40 | `be033d69fa67e65e6f11d9bebaaea4136574847e4355f22bb528edc81b238f7b` |
| `stale`（`op-4`） | `"B0 fixture: path p stale edit from A\n"` | 37 | `f06b09c2091de4cfc4af2326feeaa2747714cf79eb88584f93a415b0ccb9030c` |

同一工作区、同一路径的所有版本都是不可变对象。相同内容只存一份；对象一旦持久化，读取时按哈希和长度校验。

## 2. 传输、认证与错误

- 传输：HTTPS；JSON 为 UTF-8；对象接口正文为原始字节（`application/octet-stream`）。
- 认证：每个请求带 `Authorization: Bearer <设备令牌>`。服务端从令牌解析设备身份；请求体不重复传入 `device_id`，回执与事件中的 `device_id` 为已认证设备。
- 时间：`timestamp`、`committed_at`、`expires_at`、`retention_until` 均为 UTC 整秒 epoch。
- 幂等：修改类请求以 `operation_id` 为幂等键；通知、事件按 `(workspace_id, stream, seq)` 去重。

### 2.1 错误包络

```json
{
  "error": {
    "code": "lease_fenced",
    "message": "Fencing token 17 is no longer current for workspace_W.",
    "retryable": false,
    "workspace_id": "workspace_W",
    "details": {}
  }
}
```

`retryable = true` 表示可以在不修改请求内容和操作 ID 的前提下，按退避策略重试；`false` 表示需要先改变客户端状态（重新上传对象、重新取得写权、转入快照对账等）。

### 2.2 状态码与错误码

| HTTP | `code` | 含义 | `retryable` |
|---|---|---|---|
| 400 | `bad_request` | 请求格式或字段不合法 | false |
| 400 | `object_hash_mismatch` | 上传正文的长度或 SHA-256 与路径声明不符 | false（改用正确字节重传） |
| 401 | `unauthorized` | 缺少或无效的设备令牌 | false（重新认证） |
| 403 | `forbidden` | 无工作区权限 | false |
| 403 | `lease_required` | 新写入未携带租约 | false |
| 403 | `lease_expired` | 租约已过期 | false（续租或重新取得） |
| 403 | `lease_fenced` | `fencing_token` 已不是当前代次 | false（转入对账） |
| 404 | `receipt_not_found` | 该操作 ID 尚无已提交回执 | false |
| 404 | `object_not_found` | 对象从未上传 | false（先上传） |
| 409 | `operation_id_conflict` | 同一操作 ID 携带了不同的请求摘要 | false |
| 409 | `base_version_mismatch` | 路径当前版本与 `base_version` 不符 | false |
| 409 | `branch_mismatch` | 请求分支与登记分支不符 | false |
| 409 | `object_missing` | 操作引用的对象尚未就绪 | false（上传后用原 ID 重试） |
| 409 | `lease_held` | 取得租约时已有其他活动持有者 | false |
| 409 | `ack_regression` | ACK 小于已保存游标 | false |
| 409 | `ack_ahead` | ACK 大于事件流头部 | false |
| 410 | `history_expired` | 从该游标无法可靠重放，必须转快照 | false |
| 410 | `object_expired` | 对象已清理且不再被保留快照引用 | false → 快照 |
| 410 | `snapshot_expired` | 清单所用快照已过期 | false → 重新取快照 |
| 429 | `rate_limited` | 限流 | true（退避） |
| 507 | `storage_exhausted` | 工作区配额或磁盘空间不足 | true（空间恢复后） |
| 500 | `internal_error` | 未预期错误 | true（原 ID 重试） |

## 3. 哈希与请求摘要

### 3.1 对象哈希

对象哈希是**真实文件字节**的 SHA-256，小写十六进制、64 字符。上传、下载、清单与事件中的 `sha256` 一律使用该形式。路径 `/objects/{sha256}` 中的哈希不带算法前缀。

### 3.2 规范化请求摘要

`operation_id` 绑定一份请求摘要，用于识别同 ID 同内容重试与同 ID 不同内容冲突。摘要计算规则：

1. 取字段：`workspace_id`、`device_id`（已认证值）、`branch`、`operation_id`、`operation` 对象（不含 `lease`）。操作对象按类型取字段：`file.created`/`file.updated` 为 `type,path,base_version,sha256,size`；`file.deleted` 为 `type,path,base_version`；`file.renamed` 为 `type,from_path,from_base_version,path,base_version,sha256,size`。空值字段不写入规范化串。
2. 对象键按 Unicode 码点升序排序；无空白；分隔符为 `,` 与 `:`；字符串按 UTF-8 原样输出（不做 ASCII 转义）；整数按十进制输出。
3. 对规范化后的 UTF-8 字节做 SHA-256，取小写十六进制。

`op-1` 的规范化串与摘要（可直接用于实现自测）：

```text
{"branch":"main","device_id":"device_A","operation":{"base_version":7,"path":"p","sha256":"0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263","size":39,"type":"file.updated"},"operation_id":"op-1","workspace_id":"workspace_W"}
```

```text
request_digest = 221e52ff77c6279f1050f1e26b0642f387370c244e3086eb664d4b278c7ebd59
```

其余操作的摘要：

| 操作 | 摘要 |
|---|---|
| `op-2`（base 8，`v9`） | `763702295840575c0e9439db3ad9f20e6b99d0ef574d372b272c7eaee3f3ca07` |
| `op-3`（base 9，`v10`） | `042de4e729a9bb67902de8c50390d61d1e8de07816263cbbb9b7a92229446907` |
| `op-4`（base 7，`stale`） | `01437e936ebaa697fe66a2e17b0d5e446736489364cfdff9ecc45a12c147903d` |
| `op-5`（`q` 墓碑重建，base 2） | `dd7fa64adca8541e816ef662d2c1590a11eb1aadfc6890e5603725f913c49abe` |
| `op-6`（`q` 旧基线 0） | `d22e476e9d68ce050427267e81469a3b2c3f0d46f99ed1e194ba4e02571a75c2` |
| `op-7`（A 新租约提交，base 7） | `bc15731870d212b4a8bb5109501f1fd2158e15d8f176e573f51127c2ca33259f` |
| `op-8`（A 旧租约迟到，base 7） | `61913f7d65320e459726fcac771953cc33c7028b653e2edd1a522d74e5c3e77b` |
| `op-1` 换 `alt` 字节（base 7） | `ff533c3520a7dc2fb260e512b603ef115ed2d2eb31ec99d6c43123d0090002eb` |
| `op-1` 换基线 8（原 `v8` 字节） | `494acda2dc18c0937bb82fccc710a691c82a87ce6f9634587369adcf12d11659` |

租约字段不进入摘要：同一操作在续租或失去写权后重放，仍按原摘要比较；是否接受由“回执存在”与租约校验的顺序决定（见 5.4）。

## 4. 对象接口

### 4.1 上传

```http
PUT /api/v1/workspaces/workspace_W/objects/0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263
Authorization: Bearer <device-A-token>
Content-Type: application/octet-stream
Content-Length: 39

B0 fixture: path p version 8 from op-1
```

首次持久化返回 201；相同哈希已存在返回 200。两者都只在对象已写入同一文件系统并持久化后才返回。

```json
{
  "sha256": "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
  "size": 39,
  "status": "created",
  "durable": true
}
```

已存在时 `status` 为 `existing`。长度或哈希不符返回 400 `object_hash_mismatch`；空间不足返回 507 `storage_exhausted`，客户端保留待传任务；同一哈希重复上传永远安全。

### 4.2 下载

```http
GET /api/v1/workspaces/workspace_W/objects/0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263
Authorization: Bearer <device-B-token>
```

返回 200 与原始字节，长度和 SHA-256 必须与路径一致。从未上传返回 404 `object_not_found`；已清理且不被保留快照引用返回 410 `object_expired`，`details.snapshot` 给出固定快照入口（结构同 7.3 的 `history_expired`）。

## 5. 文件操作与回执

### 5.1 操作类型

| `type` | 必需业务字段 | 适用状态与 `base_version` |
|---|---|---|
| `file.created` | `path`、`base_version`、`sha256`、`size` | 仅用于当前不存在的路径。从未出现过：`base_version = 0`；此前删除过：`base_version = 当前墓碑版本`（如 `q@2` 重建填 2）。路径当前活动 → 409 `base_version_mismatch` |
| `file.updated` | `path`、`base_version`、`sha256`、`size` | 路径当前活动；`base_version = 当前活动版本（>=1）` |
| `file.deleted` | `path`、`base_version` | 路径当前活动；不传 `sha256`/`size`；提交后 `new_version = base_version + 1` 并留下墓碑 |
| `file.renamed` | `from_path`、`from_base_version`、`path`、`base_version`、`sha256`、`size` | 源路径当前活动；目标路径按 `created` 的规则（从未出现 0、已删除墓碑版本、活动路径当前版本）；同一事务登记两条路径；`sha256`/`size` 为源内容，通常已存在对象 |

**版本连续性。** 路径版本只递增、不复用；删除保留墓碑版本，重建从墓碑版本继续（`q@2 → q@3`）。服务端先按操作类型与路径当前状态解释基点，再校验是否等于当前状态。

所有类型都在同一工作区事务内分配一个文件事件序号。重命名只产生一个事件，但清单更新两条路径。

### 5.2 提交请求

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

### 5.3 成功响应（首次提交）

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
    "committed_at": 1795350000
  }
}
```

`replayed = false` 表示本次请求产生了提交；`true` 表示返回既有回执，未改变任何版本或事件。回执只在以下四项在同一 PostgreSQL 事务中提交后才存在：路径版本、Manifest、事件 41、`op-1` 回执。事务提交后才返回响应并推送通知。

### 5.4 提交时的校验顺序

服务端按以下顺序处理，前一步的结论决定后续是否执行：

1. 认证设备、校验工作区成员资格。
2. **按 `operation_id` 查询已提交回执。**
   - 存在且请求摘要相同 → 返回 200 原回执，`replayed = true`；不校验租约、不改变状态。
   - 存在且请求摘要不同 → 409 `operation_id_conflict`，附原回执摘要；不改状态。
3. 校验登记分支（`branch` 必须等于 `main`）→ 否则 409 `branch_mismatch`。
4. 校验租约：`lease_id` 存在、`fencing_token` 为当前代次、设备为活动写入者、未过期 → 否则 403 `lease_required` / `lease_expired` / `lease_fenced`。
5. **按操作类型**校验对象就绪：`file.created`、`file.updated`、`file.renamed` 要求引用的内容对象已持久化且哈希/长度匹配；`file.deleted` 不引用内容对象，跳过此步。缺失返回 409 `object_missing`。
6. 按操作类型与路径当前状态校验 `base_version`（见 5.1）：`created` 对从未出现的路径要求 0，对已删除路径要求当前墓碑版本，路径活动时 409 `base_version_mismatch`；`updated`/`deleted` 要求当前活动版本；`renamed` 分别校验源与目标。失败时 `details.current` 返回当前版本、哈希与删除状态。
7. 在锁定工作区写入状态行的单个事务内：校验上述条件仍然成立、分配文件流序号、更新路径版本与 Manifest、写入事件与回执、提交。事务失败则全部回滚，客户端保留待传任务。

**未提交的失败请求不绑定操作 ID。** 操作 ID 的绑定发生在首次成功提交；客户端自身必须保证同一操作 ID 永不对应两条不同内容的待传记录。

### 5.5 冲突响应示例

同 ID 不同内容（`op-1` 已提交后换 `alt` 字节）：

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

新操作 ID、基点过期：

```json
{
  "error": {
    "code": "base_version_mismatch",
    "message": "Path p is at version 8, not the submitted base_version 7.",
    "retryable": false,
    "workspace_id": "workspace_W",
    "details": {
      "operation_id": "op-4",
      "path": "p",
      "submitted_base_version": 7,
      "current": {
        "version": 8,
        "sha256": "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263",
        "size": 39,
        "deleted": false
      }
    }
  }
}
```

两种冲突都不得覆盖或删除远端内容；客户端保留本机修改与远端版本（或删除记录），在界面显示待解决。

### 5.6 墓碑路径同名重建

`q` 在版本 2 被删除，`p` 仍为版本 7，文件流头部为 40。重建必须使用 `file.created`，基点等于墓碑版本 2，而不是 0。

**成功：`q@2 → q@3`**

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

**旧规则基点 0：拒绝，且不产生事件**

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
    "message": "Path q is at version 3, not the submitted base_version 0.",
    "retryable": false,
    "workspace_id": "workspace_W",
    "details": {
      "operation_id": "op-6",
      "path": "q",
      "submitted_base_version": 0,
      "current": {
        "version": 3,
        "sha256": "92e73c1572e76f85abfea06fa713b3449d115e204d3fcdd52c97bef9c0e24528",
        "size": 39,
        "deleted": false
      }
    }
  }
}
```

拒绝前后 `head_seq` 保持 41，事件总数只增加成功重建的一次。若基点 0 在成功重建之前提交，`current` 为墓碑 `version 2 / deleted true`，同样拒绝且不产生事件。失败请求不绑定操作 ID（5.4），同一 ID 在修正基点后可以重试。

## 6. 回执查询

响应丢失后，除重发原请求外，客户端可只读查询回执。这是对本稿新增端点的提案。

```http
GET /api/v1/workspaces/workspace_W/operations/op-1
Authorization: Bearer <device-A-token>
```

已提交返回 200，正文为完整回执对象（与 5.3 的 `receipt` 相同）：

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

未提交返回 404 `receipt_not_found`。该查询不校验租约，只校验工作区权限与操作 ID 属于该工作区。查询结果与重试响应必须一致；客户端比较 `request_digest` 后才可结束本机待传项。

## 7. 事件、游标与 ACK

### 7.1 拉取事件

```http
GET /api/v1/workspaces/workspace_W/events?stream=files&after_seq=40&limit=100
Authorization: Bearer <device-B-token>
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
      "timestamp": 1795350000
    }
  ],
  "has_more": false
}
```

- 事件按 `seq` 升序；`head_seq` 是生成响应时该流的最新已提交序号。
- 事件至少一次投递。客户端按 `(workspace_id, stream, seq)` 去重；重复通知或重复拉取不得重复执行文件操作。
- `after_seq = 40`、`head_seq = 40` 时返回空数组，表示已追平。
- 删除事件携带 `path`、`base_version`、`new_version` 与 `deleted: true`；重命名事件另带 `from_path`、`from_base_version`，两条路径在同一事件内登记。
- 文件、会话与控制流各自独立游标、独立 ACK。

### 7.2 ACK

```http
POST /api/v1/workspaces/workspace_W/ack
Authorization: Bearer <device-B-token>
Content-Type: application/json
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

规则：

- 游标按已认证设备、工作区、流单调更新；相同值重复 ACK 安全，返回 200、`advanced = false`。
- 小于已保存游标 → 409 `ack_regression`；大于 `head_seq` → 409 `ack_ahead`。
- **ACK 只能在本地数据真正应用并持久化之后发送。** 服务端无法验证本机落盘，此条是客户端义务，验收用例必须断言失败时未发送 ACK。
- 快照对账完成后，ACK `snapshot_seq` 等价于确认该流截至该序号的全部事件（见 9.3）。

### 7.3 历史无法重放

当服务端不能保证 `(after_seq, head_seq]` 区间可由保留的事件与对象完整重放时，返回 410：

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
      "head_seq": 43,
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

**不变量：`snapshot.snapshot_seq >= after_seq`。** 客户端不能接受一个比自身游标更旧的快照，否则会漏掉事件。客户端收到 410 后停止按旧游标拉取，转入固定快照对账；本地修改与待传任务保留。

## 8. 租约与 fencing

### 8.1 取得

```http
POST /api/v1/workspaces/workspace_W/lease/acquire
Authorization: Bearer <device-A-token>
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
  "lease_id": "lease-A-17",
  "device_id": "device_A",
  "fencing_token": 17,
  "expires_at": 1795350030,
  "renew_after_seconds": 5,
  "stream_heads": {
    "files": 40
  }
}
```

已有其他活动持有者时返回 409 `lease_held`，`details.holder` 给出当前 `device_id`、`lease_id`、`fencing_token` 与 `expires_at`。

### 8.2 续租

```http
POST /api/v1/workspaces/workspace_W/lease/renew
```

```json
{
  "lease_id": "lease-A-17",
  "fencing_token": 17
}
```

成功返回新的 `expires_at` 与相同的 `fencing_token`。**有效租约续租保留代次。** 每次取得新租约都分配新的 `lease_id` 与更大的 `fencing_token`：换主、释放后重新取得、过期后重新取得（包括同一设备）都算新取得。过期或代次不符返回 403 `lease_expired` / `lease_fenced`；旧 `lease_id`/`fencing_token` 不能再次续租或提交。

### 8.3 释放

```http
POST /api/v1/workspaces/workspace_W/lease/release
```

```json
{
  "lease_id": "lease-A-17",
  "fencing_token": 17
}
```

```json
{
  "workspace_id": "workspace_W",
  "released": true,
  "lease_id": "lease-A-17",
  "fencing_token": 17,
  "released_at": 1795350031
}
```

正常交接必须走 P3 的交接状态机，`release` 只表示放弃写权。释放同时作废旧 `lease_id` 与 `fencing_token`；同一设备随后重新取得时获得新的 `lease_id` 与更大的代次。租约到期或换主后，旧端仍可编辑本机文件，但新提交被拒绝；旧端保留待传任务，重新取得写权并复核基线后才能提交。

### 8.4 换主后的拒写示例

B 在 A 的租约到期后取得写权：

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

A 用旧租约提交新操作 `op-4`：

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

### 8.5 同一设备重新取得后的新旧租约

夹具 `F0`。A 的 `lease-A-17/17` 在 `t0+30` 到期，期间没有提交（文件流仍 40，`p` 仍为 7）。A 在 `t0+31` 重新取得写权，即使设备仍是 `device_A`，也获得新的租约与更大的代次：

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

服务端在 `t0+40` 重启。A 重启后先提交一条仍带旧租约的待传操作 `op-8`：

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

随后 A 用新租约提交 `op-7`：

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

重启后的观测值：

| 观察点 | 操作/查询 | 预期 |
|---|---|---|
| 服务端重启后 | `lease/renew` 带 `lease-A-17/17` | 403 `lease_fenced` |
| 服务端重启后 | `lease/renew` 带 `lease-A-19/19` | 200，代次仍为 19，`expires_at` 前移 |
| 服务端重启后 | `GET /events?after_seq=40` | 仅有 `op-7` 提交的事件 41；`op-8` 不产生事件 |
| 服务端再次重启后 | `GET /operations/op-7` | 原回执仍在；`p` 版本 8 |
| A 重启后 | 待传队列 | `op-8` 保留为对账项，不可自动重发为成功；`op-7` 结束 |
| B 重启后 | 应用事件 41 | 校验 `v8` 后游标 41、ACK 41 |

重新取得后的提交仍须复核当前路径版本；若基点已变化，按冲突处理。旧租约迟到提交被拒绝不改变版本、事件和清单。

## 9. 固定快照与 Manifest

### 9.1 请求

不带 `snapshot_id` 时，服务端固定当前已提交视图并返回新的快照；带 `snapshot_id` 时，后续分页必须使用同一个快照。

```http
GET /api/v1/workspaces/workspace_W/manifest
Authorization: Bearer <device-B-token>
```

```http
GET /api/v1/workspaces/workspace_W/manifest?snapshot_id=snap_W_42&cursor=<opaque>
```

### 9.2 响应（G6 使用）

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

- `snapshot_seq`：生成清单的文件流提交序号；清单是该序号的一致视图。
- `head_seq`：生成响应时的流头部，可能大于 `snapshot_seq`；其后的事件仍按 7.1 补拉。
- `entries` 按路径的 UTF-8 字节升序；删除路径保留墓碑条目（`deleted: true`、`sha256: null`、`size: 0`），客户端按“目前不存在”处理。
- `next_cursor` 非空时分页继续；所有页使用同一 `snapshot_id`。
- 快照过期返回 410 `snapshot_expired`，`details.head_seq` 与 `details.manifest_url`（不带 `snapshot_id`）用于重新取快照；客户端保留本地修改后重试。

### 9.3 快照对账完成后

1. 客户端按清单逐项核对本机文件：仅当本机文件与“上次已应用基线”一致时才可替换；有本地修改、删除或待传任务的路径保留双方内容并登记冲突。
2. 所有路径（含墓碑）核对并落盘后，在同一 SQLite 事务登记快照游标 `snapshot_seq` 与各路径基线。
3. ACK `snapshot_seq`。自此从 `snapshot_seq + 1` 接收增量事件；对账期间提交的事件仍可补拉。
4. 快照在完成前过期 → 重新取快照，保留本地改动与待传任务，不发送 ACK。

## 10. 重启恢复不变量

### 10.1 服务端提交顺序

1. 对象写入同一文件系统的临时文件，校验长度与哈希，持久化并改名为不可变对象。
2. 在单个 PostgreSQL 事务内锁定工作区写入状态行，复核分支、租约、代次、对象、各路径基线；分配文件流序号；更新路径版本与 Manifest；写入事件与操作回执；提交。
3. 事务提交后才返回响应；随后推送 WebSocket 通知。通知失败或重复不影响数据正确性。

| 中断点 | 重启后可见的持久状态 | 客户端处理 |
|---|---|---|
| 对象落盘前 | 无对象、无版本、无事件、无回执 | 重新上传对象，用原操作 ID 重试 |
| 对象已落盘、事务未提交 | 有未引用对象；路径、头部、回执均未变 | 用原 ID 原内容重试；重试时可返回 200 `existing` 对象 |
| 事务已提交、响应丢失 | 版本、事件、回执均已存在 | 用原 ID 重试或查询回执，返回原结果，不重复提交 |
| 已响应、通知丢失 | 数据已存在 | 从本机游标补拉事件 |

服务端重启不得根据内存状态恢复版本号或回执；一切以已提交事务为准。未引用对象由第十三章容量清理回收，回收与“转为已引用”互斥。

### 10.2 客户端应用记录

客户端在替换、删除或重命名落盘前，先在本机 SQLite 写入应用记录：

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

应用顺序：持久化记录 → 同卷临时文件写入并校验 → 原子替换 → 核对实际文件字节 → 在 SQLite 同一事务更新路径基线、事件结果与连续游标 → ACK。游标只能在处理完前一序号后连续推进；不得因单条失败而跳过。

重启后的三种判定：

| 本机实际状态 | 处理 |
|---|---|
| 文件已是目标哈希 | 补记事件结果与基线，推进连续游标，再 ACK |
| 文件仍与预期基线一致 | 重试应用；成功后按上表提交 |
| 第三种内容 | 登记冲突，保存本机内容与远端版本（或删除记录）；两侧持久化后可确认收件并 ACK，界面仍显示待解决；任一侧写盘失败则不得 ACK |
| 目标被占用/空间不足 | 保留记录与游标；恢复后重试；期间不得 ACK 该事件 |

### 10.3 客户端待传队列

修改类请求在发送前必须持久化到本机队列，至少包含：`operation_id`、设备、工作区、分支、路径、基点版本、内容或哈希、租约引用、目标状态。发送成功后不立即删除；只有收到回执（响应或查询）且核对 `request_digest` 后才标记完成。响应丢失时保留原记录并用原 ID 重试。

## 11. 定版检查表

负责人定版时建议逐项确认：

- [ ] 状态码与错误码表（2.2）是否冻结；`replayed`、`previous_ack_seq`、`advanced`、`head_seq` 是否保留。
- [ ] 规范化请求摘要的字段集合与排序规则（3.2）是否由三端共用同一实现；删除只取 `type/path/base_version`。
- [ ] 墓碑重建基线规则（5.1/5.6）与按操作类型的对象就绪检查（5.4）是否冻结。
- [ ] 新取得租约的代次递增（8.2/8.5）：续租保留；同设备重新取得分配新代次。
- [ ] “回执查询先于租约校验”的幂等语义（5.4）是否接受：已提交操作的重放不需要有效租约。
- [ ] 未提交失败请求不绑定操作 ID（5.4）是否接受。
- [ ] 新增 `GET /operations/{operation_id}`（6）是否批准。
- [ ] 410 的 `snapshot_seq >= after_seq` 不变量（7.3）是否作为服务端硬约束。
- [ ] 清单是否包含删除墓碑与分页字段（9.2）。
- [ ] ACK 是客户端落盘后的自证，服务端不可验证（7.2）；验收用例需断言失败时不 ACK。
- [ ] 对象、事件、快照各自 410 错误码是否分别保留。
