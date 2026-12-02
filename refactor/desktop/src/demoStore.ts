import { computed, reactive } from 'vue'
import fixtureJson from '../../docs/protocol-draft/fixtures.json'
import { resolveConflict as resolveConflictModel } from './sync/conflict.js'
import { recoverApplyRecord } from './sync/recovery.js'
import { decideSchedule } from './sync/scheduler.js'
import {
  SYNC_POLICY_LABELS,
  type ConflictAction,
  type DemoScenario,
  type FixtureBundle,
  type SyncPolicy,
  buildDemoScenarios,
  scenarioById,
} from './sync/index.js'

const fixtures = fixtureJson as unknown as FixtureBundle

interface DemoState {
  scenarios: DemoScenario[]
  selectedId: string
  message: string
}

const state = reactive<DemoState>({
  scenarios: buildDemoScenarios(fixtures),
  selectedId: 'waiting-schedule',
  message: '',
})

const selected = computed<DemoScenario | undefined>(() =>
  scenarioById(state.scenarios, state.selectedId),
)

function selectScenario(id: string): void {
  state.selectedId = id
  state.message = ''
}

function notify(message: string): void {
  state.message = message
}

async function resolveConflictAction(
  conflictId: string,
  action: ConflictAction,
  mergedText?: string,
): Promise<void> {
  const project = selected.value?.project
  if (!project) return
  const conflict = project.conflicts.find((entry) => entry.conflictId === conflictId)
  if (!conflict) return
  try {
    const result = await resolveConflictModel(conflict, action, {
      now: project.updatedAt,
      ...(mergedText !== undefined ? { mergedText } : {}),
    })
    project.conflicts = project.conflicts.map((entry) =>
      entry.conflictId === conflictId ? result.conflict : entry,
    )
    if (result.operation) {
      project.pending = [...project.pending, result.operation]
      project.phase = 'waiting'
      project.waitReason = 'lease'
      project.waitDetail = '冲突已解决，待以最新远端版本为基线提交'
      project.ackAllowed = true
      notify('已生成解决操作，待提交；冲突副本不参与自动上传。')
    } else {
      project.phase = 'synced'
      project.waitReason = undefined
      project.waitDetail = undefined
      notify(
        action === 'accept-delete'
          ? '已接受远端删除，本机内容移除。'
          : '已采用远端内容，本机路径与远端一致。',
      )
    }
    project.updatedAt += 1
  } catch (error) {
    notify(`解决冲突失败：${String(error)}`)
  }
}

function retryWriteFailure(): void {
  const project = selected.value?.project
  if (!project?.writeFailure) return
  const failure = project.writeFailure
  const recovery = recoverApplyRecord(
    {
      eventId: failure.eventId,
      path: failure.path,
      baselineSha256: failure.baselineSha256,
      targetSha256: failure.targetSha256,
      targetVersion: failure.targetVersion,
      state: 'replaced',
    },
    failure.targetSha256,
  )
  if (recovery.kind !== 'commit') {
    notify(recovery.detail)
    return
  }
  project.writeFailure = undefined
  project.cursor = failure.seq
  project.headSeq = Math.max(project.headSeq, failure.seq)
  project.phase = 'synced'
  project.ackAllowed = true
  project.recovery = {
    kind: 'apply-record',
    label: '写盘重试成功',
    detail: recovery.detail,
    cursor: failure.seq,
    newEventSeq: [failure.seq],
    ackAllowed: true,
  }
  project.updatedAt += 1
  notify(`重试成功：事件 ${failure.seq} 已落盘并补记，游标推进到 ${failure.seq}。`)
}

function changePolicy(policy: SyncPolicy): void {
  const project = selected.value?.project
  if (!project) return
  project.policy = policy
  const now = project.updatedAt
  const decision = decideSchedule({
    policy,
    now,
    hasPending: project.pending.length > 0,
    online: project.phase !== 'offline',
    lastSuccessAt: project.lastSuccessAt ?? null,
  })
  if (project.pending.length === 0) {
    project.waitReason = undefined
    project.waitDetail = decision.detail
    project.nextRunAt = decision.dueAt
    notify(`策略已切换为${SYNC_POLICY_LABELS[policy]}：${decision.detail}`)
    return
  }
  project.waitReason =
    decision.reason === 'schedule'
      ? 'schedule'
      : decision.reason === 'entry'
        ? 'entry'
        : decision.reason === 'manual'
          ? 'manual'
          : 'debounce'
  project.waitDetail = decision.detail
  project.nextRunAt = decision.dueAt
  project.phase = 'waiting'
  project.ackAllowed = true
  project.updatedAt += 1
  notify(`策略已切换为${SYNC_POLICY_LABELS[policy]}：${decision.detail}`)
}

export function useDemoStore() {
  return {
    state,
    selected,
    fixtureId: fixtures.fixture_id,
    protocolVersion: fixtures.protocol_version,
    selectScenario,
    resolveConflictAction,
    retryWriteFailure,
    changePolicy,
    notify,
  }
}
