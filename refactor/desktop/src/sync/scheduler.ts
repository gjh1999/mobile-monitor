/**
 * 架构 4.1 的四档项目策略与手动合流。
 *
 * 该模块只计算“何时应当调度”，不判断租约与分支是否允许提交；
 * 分支/租约仍由 pending 操作与项目阶段分别表达。
 */

import type { SyncPolicy } from './types.js'

export const DEBOUNCE_MIN_MS = 300
export const DEBOUNCE_MAX_MS = 500
export const EFFECTIVE_DEBOUNCE_MS = 400
export const ENTER_BACKGROUND_DELAY_MS = 5000
export const TWELVE_HOURS_MS = 12 * 60 * 60 * 1000
export const TWENTY_FOUR_HOURS_MS = 24 * 60 * 60 * 1000

export type ScheduleReason = 'due' | 'synced' | 'offline' | 'blocked'

export interface ScheduleInput {
  policy: SyncPolicy
  now: number
  hasPending: boolean
  online: boolean
  lastSuccessAt?: number | null
  enteredAt?: number | null
  manualRequestedAt?: number | null
  /** 非空表示分支或 Git 操作检查未通过，手动合流也不能绕过。 */
  branchBlocked?: string | null
}

export interface ScheduleDecision {
  dueAt: number | null
  immediate: boolean
  reason: ScheduleReason | 'schedule' | 'lease' | 'manual' | 'entry'
  detail: string
}

const POLICY_INTERVAL_MS: Partial<Record<SyncPolicy, number>> = {
  '12h': TWELVE_HOURS_MS,
  '24h': TWENTY_FOUR_HOURS_MS,
}

export function decideSchedule(input: ScheduleInput): ScheduleDecision {
  if (input.branchBlocked) {
    return {
      dueAt: null,
      immediate: false,
      reason: 'blocked',
      detail: `分支检查未通过：${input.branchBlocked}`,
    }
  }
  if (!input.online) {
    return {
      dueAt: null,
      immediate: false,
      reason: 'offline',
      detail: '离线：变化保留在本机，重连后补拉并重试',
    }
  }
  if (!input.hasPending) {
    return {
      dueAt: null,
      immediate: false,
      reason: 'synced',
      detail: '没有待传变化',
    }
  }
  if (input.manualRequestedAt !== null && input.manualRequestedAt !== undefined) {
    return {
      dueAt: input.manualRequestedAt,
      immediate: true,
      reason: 'manual',
      detail: '手动合流：立即调度，仍校验分支与写入权',
    }
  }

  switch (input.policy) {
    case 'high':
      return {
        dueAt: input.now,
        immediate: true,
        reason: 'due',
        detail: `高优先级：防抖 ${DEBOUNCE_MIN_MS}–${DEBOUNCE_MAX_MS} ms 后处理已保存变化`,
      }
    case '12h':
    case '24h': {
      const interval = POLICY_INTERVAL_MS[input.policy]!
      const base = input.lastSuccessAt ?? input.now
      const dueAt = base + interval
      if (input.now >= dueAt) {
        return {
          dueAt,
          immediate: true,
          reason: 'due',
          detail: `已到 ${input.policy === '12h' ? '12' : '24'} 小时调度时间`,
        }
      }
      return {
        dueAt,
        immediate: false,
        reason: 'schedule',
        detail: `等待 ${input.policy === '12h' ? '12' : '24'} 小时计时到期`,
      }
    }
    case 'on-enter': {
      if (input.enteredAt === null || input.enteredAt === undefined) {
        return {
          dueAt: null,
          immediate: false,
          reason: 'entry',
          detail: '进入后同步：尚未进入项目，只记录待处理序号',
        }
      }
      const dueAt = input.enteredAt + ENTER_BACKGROUND_DELAY_MS
      if (input.now >= dueAt) {
        return {
          dueAt,
          immediate: true,
          reason: 'due',
          detail: '进入项目约 5 秒后的后台同步已到期',
        }
      }
      return {
        dueAt,
        immediate: false,
        reason: 'entry',
        detail: '进入项目后约 5 秒安排后台同步',
      }
    }
    default: {
      const exhaustive: never = input.policy
      throw new Error(`unknown sync policy: ${String(exhaustive)}`)
    }
  }
}

export function describeSchedule(decision: ScheduleDecision): string {
  if (decision.dueAt === null) return decision.detail
  return `${decision.detail}（${new Date(decision.dueAt * 1000).toISOString()}）`
}

/**
 * 低优先级项目收到文件通知时只记录待处理序号；审批通知不受影响。
 * 返回 true 表示该通知不应触发立即上传。
 */
export function shouldRecordOnly(
  policy: SyncPolicy,
  online: boolean,
  manualRequestedAt?: number | null,
): boolean {
  if (manualRequestedAt !== null && manualRequestedAt !== undefined) return false
  if (!online) return true
  return policy !== 'high'
}
