/**
 * 架构 4.6 与协议第 9/10 章：应用记录恢复、快照对账与 ACK 边界。
 */

import { sha256Hex } from './digest.js'
import type {
  ApplyRecord,
  ApplyRecoveryResult,
  SnapshotEntry,
  SnapshotEntryCheck,
} from './types.js'

/**
 * 进程重启后按应用记录恢复：
 * - 文件已是目标版本：补记结果；
 * - 仍在原基线：重试；
 * - 第三种内容：转冲突。
 */
export function recoverApplyRecord(
  record: ApplyRecord,
  observedSha256: string | null,
): ApplyRecoveryResult {
  if (record.state === 'committed') {
    return { kind: 'commit', detail: '应用记录已提交，无需重复写入' }
  }
  if (observedSha256 === record.targetSha256) {
    return {
      kind: 'commit',
      detail: `目标内容已存在（${describe(observedSha256)}），补记事件 ${record.eventId}`,
    }
  }
  if (observedSha256 === record.baselineSha256) {
    return {
      kind: 'retry',
      detail: `文件仍在原基线（${describe(observedSha256)}），可重试应用事件 ${record.eventId}`,
    }
  }
  return {
    kind: 'conflict',
    detail: `文件既非原基线也非目标内容（${describe(observedSha256)}），保留现场并转冲突`,
  }
}

function describe(sha256: string | null): string {
  return sha256 === null ? '不存在' : sha256.slice(0, 12)
}

export interface SnapshotCheck {
  snapshotId: string
  snapshotSeq: number
  afterSeq: number
  acknowledged: boolean
  cursor: number
  entries: SnapshotEntryCheck[]
  newEventSeq: number[]
}

export function createSnapshotCheck(
  snapshotId: string,
  snapshotSeq: number,
  afterSeq: number,
  entries: SnapshotEntry[],
): SnapshotCheck {
  if (snapshotSeq < afterSeq) {
    throw new Error('snapshot_seq must not be smaller than after_seq')
  }
  return {
    snapshotId,
    snapshotSeq,
    afterSeq,
    acknowledged: false,
    cursor: afterSeq,
    entries: entries.map((entry) => ({ ...entry, verified: false })),
    newEventSeq: [],
  }
}

/**
 * 核对快照中的一条路径。删除墓碑要求实际不存在（传 null）；
 * 活动路径要求实际字节的 SHA-256 与快照一致。
 */
export function verifySnapshotEntry(
  check: SnapshotCheck,
  path: string,
  actualSha256: string | null,
): SnapshotCheck {
  if (check.acknowledged && check.newEventSeq.length > 0) {
    throw new Error('snapshot is already reconciled')
  }
  const entry = check.entries.find((candidate) => candidate.path === path)
  if (!entry) throw new Error(`snapshot does not contain path ${path}`)
  const expected = entry.deleted ? null : entry.sha256
  if (actualSha256 !== expected) {
    throw new Error(
      `snapshot entry ${path} mismatch: expected ${String(expected)}, got ${String(actualSha256)}`,
    )
  }
  entry.verified = true
  return check
}

export async function verifySnapshotText(
  check: SnapshotCheck,
  path: string,
  text: string,
): Promise<SnapshotCheck> {
  return verifySnapshotEntry(check, path, await sha256Hex(text))
}

export function snapshotFullyVerified(check: SnapshotCheck): boolean {
  return check.entries.every((entry) => entry.verified)
}

export function ackSnapshot(check: SnapshotCheck): SnapshotCheck {
  if (!snapshotFullyVerified(check)) {
    throw new Error('cannot ACK snapshot before every path is verified')
  }
  check.acknowledged = true
  check.cursor = check.snapshotSeq
  return check
}

/** 对账期间的新事件不早于 snapshot_seq + 1，可按序应用并推进游标。 */
export function applyPostSnapshotEvent(
  check: SnapshotCheck,
  seq: number,
  path: string,
): SnapshotCheck {
  if (!check.acknowledged) {
    throw new Error('cannot apply incremental events before snapshot ACK')
  }
  if (seq <= check.cursor) {
    throw new Error(`event ${seq} is not after cursor ${check.cursor}`)
  }
  // 快照核对结论保持为历史事实；增量事件单独记录在 newEventSeq。
  check.newEventSeq.push(seq)
  check.cursor = seq
  return check
}
