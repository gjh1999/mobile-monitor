/**
 * 由 B0 固定夹具派生的桌面固定样例。
 *
 * 前端与 Node 检查脚本调用同一个 buildDemoScenarios()，保证界面展示的状态
 * 与测试断言使用同一组字节、版本和哈希。
 */

import { createConflict } from './conflict.js'
import { deriveProjectPhase } from './projectState.js'
import { createSnapshotCheck, verifySnapshotEntry, ackSnapshot, applyPostSnapshotEvent } from './recovery.js'
import type {
  AppliedVersion,
  ConflictRecord,
  ContentRef,
  FixtureBundle,
  LeaseView,
  PendingOperation,
  ProjectSyncView,
  RecoveryView,
  SyncPolicy,
  SyncPhase,
  WaitReason,
  WriteFailureView,
} from './types.js'

export interface DemoScenario {
  id: string
  title: string
  summary: string
  expectations: string[]
  project: ProjectSyncView
}

function contentOf(fixtures: FixtureBundle, key: string): ContentRef {
  const content = fixtures.contents[key]
  if (!content) throw new Error(`fixture content ${key} not found`)
  return { sha256: content.sha256, size: content.size, text: content.text }
}

function leaseOf(fixtures: FixtureBundle, key: 'A' | 'B', valid: boolean): LeaseView {
  const lease = fixtures.leases[key]
  if (!lease) throw new Error(`fixture lease ${key} not found`)
  return {
    leaseId: lease.lease_id,
    deviceId: lease.device_id,
    fencingToken: lease.fencing_token,
    expiresAt: lease.expires_at,
    valid,
  }
}

function makeProject(
  fixtures: FixtureBundle,
  overrides: Partial<ProjectSyncView> & {
    phaseInput?: Parameters<typeof deriveProjectPhase>[0]
  },
): ProjectSyncView {
  const t0 = fixtures.timeline.t0 ?? 1795350000
  const base: ProjectSyncView = {
    projectId: 'project_W',
    displayName: '示例项目 W',
    workspaceId: fixtures.workspace.workspace_id,
    branch: fixtures.workspace.branch,
    registeredBranch: fixtures.workspace.branch,
    deviceId: 'device_B',
    peerDeviceId: 'device_A',
    role: 'reader',
    policy: 'high',
    phase: 'synced',
    cursor: fixtures.initial.b_last_ack_seq,
    headSeq: fixtures.initial.head_seq,
    pending: [],
    conflicts: [],
    lease: leaseOf(fixtures, 'A', true),
    ackAllowed: true,
    updatedAt: t0 + 60,
  }
  const merged = { ...base, ...overrides }
  const phaseInput = overrides.phaseInput ?? {
    online: merged.phase !== 'offline',
    cursor: merged.cursor,
    headSeq: merged.headSeq,
    pendingCount: merged.pending.length,
    conflicts: merged.conflicts,
    writeFailure: merged.writeFailure,
    recovery: merged.recovery,
    waiting: merged.phase === 'waiting',
    waitReason: merged.waitReason,
  }
  const decision = deriveProjectPhase(phaseInput)
  return {
    ...merged,
    phase: decision.phase,
    ackAllowed: decision.ackAllowed,
  }
}

function pendingEdit(fixtures: FixtureBundle, now: number): PendingOperation {
  const stale = contentOf(fixtures, 'stale')
  return {
    operationId: 'local-op-1',
    deviceId: 'device_B',
    branch: fixtures.workspace.branch,
    type: 'file.updated',
    path: fixtures.initial.path.path,
    baseVersion: fixtures.initial.path.version,
    sha256: stale.sha256,
    size: stale.size,
    queuedAt: now,
    autoUpload: true,
    note: '本机已保存，等待调度',
  }
}

function conflictSample(fixtures: FixtureBundle, now: number): ConflictRecord {
  const local = contentOf(fixtures, 'stale')
  const remote = contentOf(fixtures, 'v8')
  return createConflict({
    workspaceId: fixtures.workspace.workspace_id,
    branch: fixtures.workspace.branch,
    path: fixtures.initial.path.path,
    local: {
      source: 'local',
      deleted: false,
      sha256: local.sha256,
      size: local.size,
      text: local.text,
      version: 7,
      deviceId: 'device_B',
    },
    remote: {
      source: 'remote',
      deleted: false,
      sha256: remote.sha256,
      size: remote.size,
      text: remote.text,
      version: 8,
      deviceId: 'device_A',
    },
    localBaseVersion: 7,
    remoteVersion: 8,
    eventId: 'evt_W_files_41',
    deviceId: 'device_B',
    detectedAt: now,
  })
}

function deleteConflictSample(fixtures: FixtureBundle, now: number): ConflictRecord {
  const local = contentOf(fixtures, 'q3')
  const tombstone = fixtures.initial.tombstones.find((entry) => entry.path === 'q')
  return createConflict({
    workspaceId: fixtures.workspace.workspace_id,
    branch: fixtures.workspace.branch,
    path: 'q',
    local: {
      source: 'local',
      deleted: false,
      sha256: local.sha256,
      size: local.size,
      text: local.text,
      version: 0,
      deviceId: 'device_B',
    },
    remote: {
      source: 'remote',
      deleted: true,
      sha256: null,
      size: 0,
      version: tombstone?.version ?? 2,
      deviceId: 'device_A',
    },
    localBaseVersion: 0,
    remoteVersion: tombstone?.version ?? 2,
    eventId: 'evt_W_files_delete_q',
    deviceId: 'device_B',
    detectedAt: now,
  })
}

function appliedP7(fixtures: FixtureBundle): Record<string, AppliedVersion> {
  return {
    [fixtures.initial.path.path]: {
      version: fixtures.initial.path.version,
      sha256: fixtures.initial.path.sha256,
      deleted: false,
    },
  }
}

function writeFailureSample(fixtures: FixtureBundle, now: number): WriteFailureView {
  const v8 = contentOf(fixtures, 'v8')
  return {
    eventId: 'evt_W_files_41',
    stream: 'files',
    seq: 41,
    path: fixtures.initial.path.path,
    targetVersion: 8,
    targetSha256: v8.sha256,
    baselineSha256: fixtures.initial.path.sha256,
    code: 'apply_write_failed',
    message: '目标文件替换失败（模拟：编辑器占用 / 磁盘写入错误）',
    occurredAt: now,
    ackForbiddenSeq: 41,
    retryable: true,
  }
}

function snapshotRecoveryView(fixtures: FixtureBundle): RecoveryView {
  const check = createSnapshotCheck(
    fixtures.snapshot.snapshot_id,
    fixtures.snapshot.snapshot_seq,
    fixtures.initial.b_last_ack_seq,
    fixtures.snapshot.entries.map((entry) => ({
      path: entry.path,
      version: entry.version,
      sha256: entry.sha256,
      size: entry.size,
      deleted: entry.deleted,
    })),
  )
  const v9 = contentOf(fixtures, 'v9')
  verifySnapshotEntry(check, 'p', v9.sha256)
  // q 为删除墓碑，核对时不要求内容对象；这里故意留到下一步，展示对账中状态。
  return {
    kind: 'snapshot',
    label: '历史已清理，快照对账中',
    detail: 'p 已核对，q 墓碑待核对；对账完成前不推进游标',
    cursor: check.cursor,
    snapshotId: check.snapshotId,
    snapshotSeq: check.snapshotSeq,
    afterSeq: check.afterSeq,
    entries: check.entries.map((entry) => ({ ...entry })),
    newEventSeq: [],
    ackAllowed: check.acknowledged,
  }
}

function reconciledView(fixtures: FixtureBundle): RecoveryView {
  const check = createSnapshotCheck(
    fixtures.snapshot.snapshot_id,
    fixtures.snapshot.snapshot_seq,
    fixtures.initial.b_last_ack_seq,
    fixtures.snapshot.entries.map((entry) => ({
      path: entry.path,
      version: entry.version,
      sha256: entry.sha256,
      size: entry.size,
      deleted: entry.deleted,
    })),
  )
  verifySnapshotEntry(check, 'p', contentOf(fixtures, 'v9').sha256)
  verifySnapshotEntry(check, 'q', null)
  ackSnapshot(check)
  applyPostSnapshotEvent(check, 43, 'p')
  return {
    kind: 'snapshot',
    label: '快照对账完成',
    detail: '快照 42 全部路径核对完成，已应用事件 43；最终游标 43',
    cursor: check.cursor,
    snapshotId: check.snapshotId,
    snapshotSeq: check.snapshotSeq,
    afterSeq: check.afterSeq,
    entries: check.entries.map((entry) => ({ ...entry })),
    newEventSeq: [...check.newEventSeq],
    ackAllowed: true,
  }
}

export function buildDemoScenarios(fixtures: FixtureBundle): DemoScenario[] {
  const now = (fixtures.timeline.t0 ?? 1795350000) + 60
  const v8 = contentOf(fixtures, 'v8')
  const stale = contentOf(fixtures, 'stale')

  const waitingScheduleProject = makeProject(fixtures, {
    phase: 'waiting',
    policy: '12h',
    waitReason: 'schedule',
    waitDetail: '上次成功同步后未满 12 小时；变化已登记待传',
    lastSuccessAt: (fixtures.timeline.t0 ?? 1795350000) - 3600,
    nextRunAt:
      (fixtures.timeline.t0 ?? 1795350000) - 3600 + 12 * 60 * 60 * 1000,
    pending: [pendingEdit(fixtures, now)],
  })

  const waitingLeaseProject = makeProject(fixtures, {
    phase: 'waiting',
    policy: 'high',
    role: 'reader',
    waitReason: 'lease',
    waitDetail: '本机已保存变化，但 device_A 持有 lease-A-17（fencing 17），等待写入权',
    nextRunAt: null,
    pending: [pendingEdit(fixtures, now)],
  })

  const writeFailureProject = makeProject(fixtures, {
    phase: 'write-failed',
    cursor: 40,
    headSeq: 41,
    writeFailure: writeFailureSample(fixtures, now),
    pending: [],
  })

  const conflict = conflictSample(fixtures, now)
  const conflictProject = makeProject(fixtures, {
    phase: 'conflict',
    cursor: 41,
    headSeq: 41,
    conflicts: [conflict],
    pending: [],
  })

  const deleteConflict = deleteConflictSample(fixtures, now)
  const deleteConflictProject = makeProject(fixtures, {
    phase: 'conflict',
    cursor: 41,
    headSeq: 41,
    conflicts: [deleteConflict],
    pending: [],
  })

  const recoveredProject = makeProject(fixtures, {
    phase: 'recovering',
    cursor: 41,
    headSeq: 41,
    recovery: {
      kind: 'apply-record',
      label: '应用记录恢复完成',
      detail: '重启后发现 p 已是事件 41 的目标内容，补记结果并推进游标到 41',
      cursor: 41,
      newEventSeq: [41],
      ackAllowed: true,
    },
  })

  const reconcilingProject = makeProject(fixtures, {
    phase: 'recovering',
    cursor: 40,
    headSeq: 43,
    recovery: snapshotRecoveryView(fixtures),
  })

  const reconciledProject = makeProject(fixtures, {
    phase: 'recovering',
    cursor: 43,
    headSeq: 43,
    recovery: reconciledView(fixtures),
  })

  return [
    {
      id: 'waiting-schedule',
      title: '等待：12 小时调度未到期',
      summary:
        '本机修改已保存并登记待传；项目策略为每 12 小时，计时未到。等待与冲突在界面上使用不同状态与颜色。',
      expectations: [
        `主状态为“等待”，等待原因为“等待调度时间”`,
        `待传变化保持 1 项，SHA-256 为 ${stale.sha256.slice(0, 16)}…`,
        `下次调度时间由上次成功同步加 12 小时计算`,
      ],
      project: waitingScheduleProject,
    },
    {
      id: 'waiting-lease',
      title: '等待：写入权在其他设备',
      summary:
        '本机为只读接收方，已有本机修改但 device_A 持有有效租约。界面显示等待写入权，不误报冲突。',
      expectations: [
        '主状态为“等待”，等待原因为“等待写入权”',
        '租约显示 lease-A-17 / fencing 17',
        '本机修改保留在待传队列，不提交、不覆盖远端',
      ],
      project: waitingLeaseProject,
    },
    {
      id: 'write-failed',
      title: '写盘失败：游标不前进',
      summary:
        '应用事件 41（p 版本 8）时目标文件替换失败。界面显示写盘失败与重试入口；事件 41 不得 ACK，游标停在 40。',
      expectations: [
        `主状态为“写盘失败”`,
        `游标保持 40，事件头部 41，ACK 41 被禁止`,
        `目标 SHA-256 为 ${v8.sha256.slice(0, 16)}…，可重试`,
      ],
      project: writeFailureProject,
    },
    {
      id: 'conflict-edit',
      title: '冲突：双方都修改了 p',
      summary:
        '本机基于版本 7 修改 p（另存为冲突副本），远端已提交版本 8。界面并列展示双方内容、哈希与大小，等待用户选择。',
      expectations: [
        '主状态为“冲突待解决”',
        `本机侧 SHA-256 为 ${stale.sha256}`,
        `远端侧 SHA-256 为 ${v8.sha256}`,
        `冲突副本路径为 ${conflict.copyPath}`,
        '双方内容与记录持久化后允许 ACK 41，但不自动合并或覆盖',
      ],
      project: conflictProject,
    },
    {
      id: 'conflict-delete',
      title: '冲突：远端删除与本机新建',
      summary:
        '远端保留 q 的删除墓碑，本机新建了 q。远端删除与本机修改同样构成冲突，界面展示“已删除”与“本机内容”，可接受删除。',
      expectations: [
        '主状态为“冲突待解决”',
        '远端侧显示已删除墓碑（版本 2）',
        `本机侧保留 q 内容，SHA-256 为 ${contentOf(fixtures, 'q3').sha256}`,
        '接受删除后才移除本机内容',
      ],
      project: deleteConflictProject,
    },
    {
      id: 'recovered-apply',
      title: '恢复：重启补记应用记录',
      summary:
        '进程在替换文件后、写游标前退出。重启发现文件已是目标版本，补记事件 41 并推进游标，状态回到已同步。',
      expectations: [
        '恢复视图显示补记事件 41',
        '游标从 40 推进到 41',
        `p 的实际内容哈希为 ${v8.sha256}`,
        '恢复完成后允许 ACK 41',
      ],
      project: recoveredProject,
    },
    {
      id: 'reconciling',
      title: '恢复：历史已清理，快照对账中',
      summary:
        '从游标 40 补拉遇到 history_expired，转入固定快照 42。p 已核对，q 墓碑待核对；对账完成前不推进游标。',
      expectations: [
        '主状态为“恢复中”，快照 ID snap_W_42',
        'p 已核对、q 待核对，全部路径核对前禁止 ACK 42',
        '游标停在 40，不在对账期间接受增量事件',
      ],
      project: reconcilingProject,
    },
    {
      id: 'reconciled',
      title: '恢复：快照对账完成并追平事件',
      summary:
        '快照 42 全部路径核对完成并 ACK，随后应用事件 43（p 版本 10），最终游标 43。',
      expectations: [
        '快照全部路径已核对，ACK 42',
        '应用事件 43 后游标为 43',
        `p 的内容哈希为 ${contentOf(fixtures, 'v10').sha256}`,
      ],
      project: reconciledProject,
    },
  ]
}

export function scenarioById(
  scenarios: DemoScenario[],
  id: string,
): DemoScenario | undefined {
  return scenarios.find((scenario) => scenario.id === id)
}

export function summarizePhase(phase: SyncPhase, reason?: WaitReason | null): string {
  if (phase === 'waiting' && reason) {
    return `等待（${reason}）`
  }
  return phase
}
