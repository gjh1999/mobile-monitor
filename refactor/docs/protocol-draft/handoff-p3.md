# P3 交接记录要求：项目内两个线程与 IDE 占用

- 状态：**草案，供负责人与 B3、C3 定版**。本文件只规定交接记录要保存和核对什么，不冻结正式交接 API、HTTP 路径或数据库表结构；这些由负责人在 P3/B3 定版。
- 依据：架构 8.1–8.3（交接流程、状态机、执行状态限制）、第十六章 P3 用例、R51 [项目控制](../../../docs/PROJECT_CONTROL.md) 的占用上报与失败恢复。
- 目标：同一项目从 A 交到 B 之前、之中与之后，两个 Codex 线程和一个已登记的 IDE 窗口都不能被静默忽略；B 在清单全部满足前不得执行，A 的界面要显示具体未满足项。

## 1. 交接记录绑定什么

每份交接记录以 `handoff_id` 唯一标识，绑定：

| 字段组 | 内容 |
|---|---|
| 身份 | `handoff_id`、工作区/项目（GitHub 仓库标识）、源设备、目标设备、创建/更新时间 |
| 代码 | 登记分支、基准提交、文件快照 ID、文件流游标、清单哈希 |
| 会话 | 项目内全部受管线程（不论空闲或进行中）、每条线程的最后完成轮次、原生记录哈希、控制权与未决审批 |
| 占用 | 已登记的 IDE 窗口、终端适配器会话与其他人工占用；均按“窗口 + 工作区/项目”唯一 |
| 状态 | 交接状态、逐步完成记录、阻塞项、重试与超时记录 |
| 审批 | 来源端待审批项与已决回执（请求 ID、线程、决定、有效期、执行回执） |

记录在服务端持久化，按 `handoff_id` 查询；中断后凭 `handoff_id` 查询已完成步骤并重试。租约超时只撤销旧写权，不得把异常中断登记为正常交接。

## 2. 两个线程的要求

同一项目有两个受管线程时，记录必须同时列出两条，即使一条已经空闲。只登记“正在执行”的线程会漏掉空闲线程在交接后被重新接入的风险。

| 要求 | 说明 |
|---|---|
| 完整枚举 | 交接开始时登记项目内全部受管线程；`QUIESCING` 期间出现的新线程必须加入清单并重新核对，否则阻止交还 |
| 线程标识 | 使用 Codex 原生线程 UUID；目标端恢复后线程 ID 不变（C0 已验证跨目录接续） |
| 控制权 | 每条线程标注当前控制设备与控制状态（`WRITE` / `READ_ONLY` / `OBSERVER`）；项目写权仍由工作区租约唯一持有 |
| 最后完成轮次 | 记录最后完成轮次 ID、完成时间与原生记录 SHA-256；用于目标端核对历史完整、旧工具调用未重放 |
| 未决审批 | 逐条记录 `request_id`、所属线程、状态（`pending` / `resolved` / `unknown`）、有效期、来源设备、决定回执位置；结果未知按阻塞处理 |
| 空闲判定 | “空闲”= 无在途轮次、无未决审批、无待发送消息；仅界面无输入不等于空闲 |
| 结束动作 | 线程一结束不删除其记录；线程二的待审批必须先决定并记录回执，再结束线程。结束后重新核对整个占用集合 |
| 目标端恢复 | 目标端只恢复用户选择的原线程；同一线程 ID、完整历史、映射后的工作目录三项核对通过后才开放执行；恢复阶段不得执行旧工具调用 |

## 3. IDE 占用的要求

沿用 R51 的活动上报模型，交接记录保存每个窗口的以下字段：

| 字段 | 说明 |
|---|---|
| `source` | `vscode` 或 `pycharm` |
| `session_id` | 每个窗口与工作区组合唯一；多根工作区按登记项目分别上报 |
| `sequence` | 单调递增；`close` 必须使用比此前更大的序号 |
| `event` | `open` / `heartbeat` / `close` |
| `state` | `open` / `stale` / `closed` / `unverified` |
| `device_id`、`path` | 上报设备与本机项目路径；目标端记录映射后的路径 |
| `last_report_at` | 最近一次上报或心跳时间 |

要求：

1. **失联不自动释放。** 超过 30 秒无心跳显示 `stale`，但仍视为占用并阻止交还；只有收到同一窗口的 `close`（更高序号）或操作者确认进程已退出并执行等价于 R51 `--release-confirmed` 的人工确认后，才可从清单移除。
2. **乱序与重复。** 低序号或重复事件不改变状态；重复 `close` 幂等。关闭事件在断网时保存到本机并在重连后重发。
3. **窗口关闭才释放。** VS Code、PyCharm 的项目占用随对应窗口正常关闭释放；进程异常终止保留占用，状态为 `unverified` 或 `stale`，等待核对。
4. **记录与交接同步。** 交接开始后新上报的 `open` 或人工占用使记录回到 `QUIESCING` 核对；不允许以“清单生成后未再变化”为由跳过复查。
5. **目标端核对。** B 取得写权后在 `RECONCILING` 中核对映射路径与本机 IDE 占用；本机新打开的窗口同样阻止开放执行，直到登记或交还。

## 4. 交接状态与阻塞条件

状态序列（架构 8.2）：

```text
ACTIVE → QUIESCING → SYNCING → SNAPSHOT_COMMITTED → LEASE_RELEASED
       → TARGET_ACQUIRED → RECONCILING → ACTIVE
```

| 阶段 | 必须完成/核对 | 未满足时 |
|---|---|---|
| `QUIESCING` | 枚举全部线程与占用；暂停接入新执行者；等待在途轮次结束；审批得到确定结果 | 保持 `QUIESCING`，列出阻塞项 |
| `SYNCING` | 待上传文件完成；最新 Codex 事件已同步；服务器已收到完整会话 | 保持 `SYNCING`，显示待传/待同步项 |
| `SNAPSHOT_COMMITTED` | 同一交接点的文件快照、线程检查点、审批结果均已持久化；记录快照 ID 与游标 | 不推进；源端保留本地状态 |
| `LEASE_RELEASED` | 服务器记录源端已交还并保留目标设备与交接点 | 不放开目标端 |
| `TARGET_ACQUIRED` | 目标端取得写权；代次核对通过 | 旧代次写入被拒 |
| `RECONCILING` | 目标端只做恢复与验证：拉取遗漏事件、核对清单与路径映射、核对两条线程检查点与选定原线程、确认审批回执 | 未核验不能执行；未核验目标端不得写入 |
| `ACTIVE` | 文件、会话、路径映射均与交接点一致，且无新增占用 | 若有新增占用，回到核对并显示阻塞 |

**阻止交还的典型阻塞（同时列出全部，不只第一条）：**

- 线程仍在执行或仍有在途轮次（`thread_active`）。
- 线程有待审批或审批结果未知（`approval_pending` / `approval_unknown`）。
- IDE/终端占用仍打开或失联未核对（`ide_open` / `occupancy_unverified`）。
- 存在尚未完成的上传或同步事件（`pending_upload`）。
- 交接开始后出现新的写入者或占用（`new_writer`）。
- 文件快照或线程检查点缺失（`snapshot_missing`）。
- 目标端文件、线程或路径映射未核验（`target_unverified`）。

建议服务端错误码（B3 定版）：

| 错误码 | 界面提示 |
|---|---|
| `handoff_blocked_thread_active` | 仍有线程在执行，结束后再交还 |
| `handoff_blocked_approval_pending` | 线程有待审批，处理后重试 |
| `handoff_blocked_approval_unknown` | 审批结果未知，先核对来源端执行回执 |
| `handoff_blocked_ide_open` | IDE 窗口仍占用，关闭后重试 |
| `handoff_blocked_occupancy_unverified` | 占用来源失联，确认进程退出后人工确认 |
| `handoff_blocked_pending_upload` | 仍有文件或事件待同步 |
| `handoff_blocked_new_writer` | 交接期间出现新的写入者，重新核对 |
| `handoff_blocked_snapshot_missing` | 文件快照或线程检查点缺失 |
| `handoff_blocked_target_unverified` | 目标端文件、线程或路径尚未核验 |

## 5. 示例记录

项目 `owner/repo`，源设备 `device_A`，目标设备 `device_B`。线程一 `T1` 已空闲，线程二 `T2` 停在待审批 `AP-1`，VS Code 窗口 `VS-1` 打开。

```json
{
  "handoff_id": "handoff-20261202-001",
  "workspace_id": "workspace_W",
  "project_id": "owner/repo",
  "source_device_id": "device_A",
  "target_device_id": "device_B",
  "branch": "main",
  "base_commit": "0123456789abcdef0123456789abcdef01234567",
  "state": "QUIESCING",
  "created_at": 1795350000,
  "updated_at": 1795350010,
  "file_checkpoint": {
    "snapshot_id": null,
    "snapshot_seq": null,
    "files_cursor": 40,
    "manifest_sha256": null
  },
  "path_mapping": [
    {
      "source_path": "D:\\Work\\repo",
      "target_path": "E:\\Lanxi\\repo"
    }
  ],
  "threads": [
    {
      "thread_id": "019a2f8e-0000-7000-8000-000000000001",
      "control": "WRITE",
      "state": "IDLE",
      "last_completed_turn": {
        "turn_id": "turn-9",
        "completed_at": 1795349000,
        "native_record_sha256": "5c1f0d2a9e...省略..."
      },
      "pending_approvals": []
    },
    {
      "thread_id": "019a2f8e-0000-7000-8000-000000000002",
      "control": "WRITE",
      "state": "WAITING_APPROVAL",
      "last_completed_turn": {
        "turn_id": "turn-3",
        "completed_at": 1795349500,
        "native_record_sha256": "8a7b3c4d5e...省略..."
      },
      "pending_approvals": [
        {
          "request_id": "AP-1",
          "state": "pending",
          "expires_at": 1795350600,
          "source_device_id": "device_A"
        }
      ]
    }
  ],
  "ide_occupancy": [
    {
      "source": "vscode",
      "session_id": "VS-1",
      "sequence": 7,
      "event": "heartbeat",
      "state": "open",
      "device_id": "device_A",
      "path": "D:\\Work\\repo",
      "last_report_at": 1795350005
    }
  ],
  "terminal_occupancy": [],
  "blockers": [
    {
      "code": "handoff_blocked_thread_active",
      "thread_id": "019a2f8e-0000-7000-8000-000000000002"
    },
    {
      "code": "handoff_blocked_approval_pending",
      "request_id": "AP-1"
    },
    {
      "code": "handoff_blocked_ide_open",
      "session_id": "VS-1"
    }
  ],
  "steps": [
    {"name": "QUIESCING", "status": "pending", "evidence": null},
    {"name": "SYNCING", "status": "pending", "evidence": null},
    {"name": "SNAPSHOT_COMMITTED", "status": "pending", "evidence": null},
    {"name": "LEASE_RELEASED", "status": "pending", "evidence": null},
    {"name": "TARGET_ACQUIRED", "status": "pending", "evidence": null},
    {"name": "RECONCILING", "status": "pending", "evidence": null}
  ]
}
```

记录随推进更新：审批 `AP-1` 得到决定并写入回执 → `T2` 结束 → `VS-1` 发送 `close`（`sequence 8`）→ 重新核对占用为空 → 提交快照与线程检查点 → 释放租约。目标端 `RECONCILING` 时核对 `T1`、`T2` 记录、文件清单与路径映射，恢复选定的原线程后才进入 `ACTIVE`。

## 6. 与第十六章 P3 用例的对应

| 用例步骤 | 记录中的观察值 | 通过条件 |
|---|---|---|
| A 的同一项目有两个线程和一个已登记 IDE 占用 | `threads` 两条 + `ide_occupancy` 一条 | 清单完整；空闲线程也被登记 |
| 线程一结束、线程二等待审批时请求交还 | 状态保持 `QUIESCING`；`blockers` 同时列出审批与 IDE | B 不能取得可执行写权；A 显示具体阻塞 |
| 结束线程二 | `T2` 状态改为 `IDLE`，审批回执已持久化 | 未决项清空后仍需复查 IDE |
| 释放 IDE | `VS-1` 收到更高序号 `close`，`state closed` | 失联或低序号关闭不释放 |
| 全部交还后 B 执行 | `SNAPSHOT_COMMITTED`、`LEASE_RELEASED`、`TARGET_ACQUIRED`、`RECONCILING` 逐步完成 | B 核对文件、线程与路径映射后才执行；重复决定可查同一回执；重连不重复弹窗或执行 |
