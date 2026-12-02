/**
 * 由同步事实推导项目主状态与 ACK 是否允许。
 *
 * 主状态按用户处理优先级排列：暂停/错误/冲突先于普通等待；
 * 写盘失败与恢复未完成时禁止 ACK，游标停在最后完整处理的事件。
 */

import type {
  ConflictRecord,
  RecoveryView,
  SyncPhase,
  WaitReason,
  WriteFailureView,
} from './types.js'

export interface PhaseInput {
  online: boolean
  pausedReason?: string | null
  storageExhausted?: boolean
  writeFailure?: WriteFailureView | null
  conflicts?: ConflictRecord[]
  recovery?: RecoveryView | null
  syncing?: boolean
  waiting?: boolean
  waitReason?: WaitReason | null
  pendingCount?: number
  cursor: number
  headSeq: number
}

export interface PhaseDecision {
  phase: SyncPhase
  reasons: string[]
  ackAllowed: boolean
  ackBlockedSeq?: number
  ackBlockedReason?: string
}

export function deriveProjectPhase(input: PhaseInput): PhaseDecision {
  const reasons: string[] = []
  const openConflicts = (input.conflicts ?? []).filter(
    (conflict) => conflict.status === 'open',
  )

  if (input.pausedReason) {
    reasons.push(`分支/Git 检查暂停：${input.pausedReason}`)
    return {
      phase: 'paused',
      reasons,
      ackAllowed: false,
      ackBlockedReason: '分支或 Git 操作未结束，暂停远端应用与 ACK',
    }
  }
  if (input.storageExhausted) {
    reasons.push('工作区配额或磁盘空间不足，待传任务保留')
    return {
      phase: 'storage-exhausted',
      reasons,
      ackAllowed: false,
      ackBlockedReason: '空间不足，写盘结果未确认',
    }
  }
  if (input.writeFailure) {
    reasons.push(
      `事件 ${input.writeFailure.seq}（${input.writeFailure.path}）写盘失败：${input.writeFailure.message}`,
    )
    reasons.push(`游标停在 ${input.cursor}；事件 ${input.writeFailure.ackForbiddenSeq} 不得 ACK`)
    return {
      phase: 'write-failed',
      reasons,
      ackAllowed: false,
      ackBlockedSeq: input.writeFailure.ackForbiddenSeq,
      ackBlockedReason: '目标文件未落盘，禁止确认该事件',
    }
  }
  if (openConflicts.length > 0) {
    reasons.push(
      `保留 ${openConflicts.length} 个冲突的双方内容，等待用户选择保留、合并或接受删除`,
    )
    // 冲突双方与记录持久化后可以确认收件；界面仍显示待解决。
    return { phase: 'conflict', reasons, ackAllowed: true }
  }
  if (input.recovery && !input.recovery.ackAllowed) {
    reasons.push(input.recovery.detail)
    return {
      phase: 'recovering',
      reasons,
      ackAllowed: false,
      ackBlockedReason: '恢复或快照对账尚未完成，不能推进游标',
    }
  }
  if (input.recovery) {
    // 已完成的恢复只作为说明保留，不再阻塞主状态。
    reasons.push(input.recovery.detail)
  }
  if (!input.online) {
    reasons.push('离线，等待重连后补拉事件并重试待传任务')
    return {
      phase: 'offline',
      reasons,
      ackAllowed: false,
      ackBlockedReason: '离线，无法发送 ACK',
    }
  }
  if (input.syncing) {
    reasons.push('正在应用远端事件或提交本地变化')
    return { phase: 'syncing', reasons, ackAllowed: true }
  }
  if (input.waiting) {
    reasons.push(
      input.waitReason ? `等待原因：${input.waitReason}` : '存在尚未调度或未取得写入权的待传变化',
    )
    return { phase: 'waiting', reasons, ackAllowed: true }
  }
  if ((input.pendingCount ?? 0) > 0) {
    reasons.push(`有 ${input.pendingCount} 项待传变化`)
    return { phase: 'waiting', reasons, ackAllowed: true }
  }
  if (input.cursor < input.headSeq) {
    reasons.push(`游标 ${input.cursor} 落后于事件头部 ${input.headSeq}`)
    return { phase: 'waiting', reasons, ackAllowed: true }
  }
  reasons.push('本机游标与事件头部一致')
  return { phase: 'synced', reasons, ackAllowed: true }
}

export function countOpenConflicts(conflicts: ConflictRecord[]): number {
  return conflicts.filter((conflict) => conflict.status === 'open').length
}

export function canAdvanceCursor(
  cursor: number,
  seq: number,
  phase: PhaseDecision,
): boolean {
  if (seq <= cursor) return false
  if (!phase.ackAllowed) return false
  return true
}
