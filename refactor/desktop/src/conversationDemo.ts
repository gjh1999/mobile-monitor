/**
 * C2 会话同步固定展示样例。
 *
 * 界面与 Node 固定样例使用同一组 `conversationFixture.ts` 内存替身和
 * `ConversationClient` 状态模型。这里只做演示编排，不连接真实 A2/B2 组件。
 */

import { computed, reactive } from 'vue'
import {
  ConversationClient,
  ConversationFixtureAdapter,
  ConversationProtocolError,
  MemoryConversationStore,
  createConversationSampleEnvironment,
  type ConversationDeletionProgress,
  type ConversationDeletionRecord,
  type ConversationEventInput,
  type ConversationOutboxRecord,
  type ConversationThreadView,
  type ConversationSampleEnvironment,
} from './sync/index.js'

const FIXED_NOW = 1795353000

export interface ConversationDemoCounters {
  adapterSends: number
  adapterLookups: number
  eventsPosted: number
  eventsDeduped: number
  tombstones: number
  lateRejected: number
  replays: number
  toolExecutions: 0
}

export interface ConversationDemoSnapshot {
  deviceId: string
  workspaceId: string
  offline: boolean
  selectedThreadId: string
  threads: ConversationThreadView[]
  outbox: ConversationOutboxRecord[]
  deletions: ConversationDeletionRecord[]
  progress: ConversationDeletionProgress | null
  counters: ConversationDemoCounters
  banner: string
  canCompose: boolean
  deletedThreadCount: number
}

export interface ConversationDemoAction {
  id: string
  label: string
  hint: string
}

export interface ConversationDemoScenario {
  id: string
  title: string
  summary: string
  expectations: string[]
  actions: ConversationDemoAction[]
  snapshot: ConversationDemoSnapshot
}

export interface ActionRunResult {
  message: string
  clearDraft?: boolean
}

interface Runtime {
  snapshot(): ConversationDemoSnapshot
  run(actionId: string, draft: string): Promise<ActionRunResult>
}

interface DemoState {
  scenarios: ConversationDemoScenario[]
  selectedId: string
  threadId: string
  draft: string
  message: string
  busy: boolean
  ready: boolean
  error: string
}

const state = reactive<DemoState>({
  scenarios: [],
  selectedId: '',
  threadId: '',
  draft: '离线也要立即看到',
  message: '',
  busy: false,
  ready: false,
  error: '',
})

const runtimes = new Map<string, Runtime>()
const selected = computed(() =>
  state.scenarios.find((scenario) => scenario.id === state.selectedId),
)
const snapshot = computed(() => selected.value?.snapshot)
const selectedThread = computed(() => {
  const current = snapshot.value
  if (!current) return undefined
  return (
    current.threads.find((thread) => thread.threadId === state.threadId) ??
    current.threads.find((thread) => !thread.deleted) ??
    current.threads[0]
  )
})

let readyPromise: Promise<void> | null = null

function ids(prefix: string): () => string {
  let counter = 0
  return () => `${prefix}-${(counter += 1)}`
}

function makeDevice(
  env: ConversationSampleEnvironment,
  deviceId: string,
  options: { adapter?: ConversationFixtureAdapter; store?: MemoryConversationStore } = {},
): {
  client: ConversationClient
  store: MemoryConversationStore
  adapter: ConversationFixtureAdapter
} {
  const store = options.store ?? new MemoryConversationStore()
  const adapter = options.adapter ?? new ConversationFixtureAdapter()
  const client = new ConversationClient({
    deviceId,
    workspaceId: env.coordinator.workspaceId,
    transport: env.coordinator.transportFor(deviceId),
    adapter,
    store,
    now: () => FIXED_NOW,
    idFactory: ids(`${deviceId}-demo`),
  })
  return { client, store, adapter }
}

function buildSnapshot(
  env: ConversationSampleEnvironment,
  device: { client: ConversationClient; adapter: ConversationFixtureAdapter },
  options: {
    selectedThreadId: string
    banner: string
    canCompose: boolean
    progress?: ConversationDeletionProgress | null
    replays?: number
  },
): ConversationDemoSnapshot {
  const clientState = device.client.snapshot()
  const counters = env.coordinator.counters
  return {
    deviceId: device.client.deviceId,
    workspaceId: env.coordinator.workspaceId,
    offline: device.client.offline,
    selectedThreadId: options.selectedThreadId,
    threads: clientState.threads,
    outbox: clientState.outbox,
    deletions: clientState.deletions,
    progress: options.progress ?? null,
    counters: {
      adapterSends: device.adapter.sendCalls.length,
      adapterLookups: device.adapter.lookupCalls,
      eventsPosted: counters.eventsPosted,
      eventsDeduped: counters.eventsDeduped,
      tombstones: counters.deletionsRegistered,
      lateRejected: counters.lateEventsRejected,
      replays: options.replays ?? 0,
      toolExecutions: 0,
    },
    banner: options.banner,
    canCompose: options.canCompose,
    deletedThreadCount: clientState.threads.filter((thread) => thread.deleted).length,
  }
}

async function createEnvironment(): Promise<ConversationSampleEnvironment> {
  return createConversationSampleEnvironment({ now: () => FIXED_NOW })
}

function toMessage(error: unknown): string {
  if (error instanceof ConversationProtocolError) {
    return `${error.code}: ${error.message}`
  }
  return String(error)
}

async function buildOfflineBubbleRuntime(): Promise<Runtime> {
  const env = await createEnvironment()
  const b = makeDevice(env, 'device_B')
  await b.client.restore()
  await b.client.sync()
  b.client.disconnect()
  let banner = 'B 已离线。输入消息后气泡立即显示为待发送；此时不会调用来源适配器。'
  let selectedThreadId = env.targetThreadId
  const runtime: Runtime = {
    snapshot: () =>
      buildSnapshot(env, b, {
        selectedThreadId,
        banner,
        canCompose: true,
      }),
    async run(actionId, draft) {
      if (actionId === 'send') {
        if (!draft.trim()) return { message: '请输入消息内容。' }
        const result = await b.client.composeMessage(env.targetThreadId, draft)
        banner =
          result.status === 'pending'
            ? `气泡已显示（${result.itemId}），状态待发送；尚未调用来源适配器。重连后只发送一次。`
            : `气泡状态 ${result.status}：${result.detail}`
        return { message: banner, clearDraft: true }
      }
      if (actionId === 'reconnect') {
        await b.client.reconnect()
        banner = `B 已重连。适配器调用 ${b.adapter.sendCalls.length} 次，服务端事件 ${env.coordinator.counters.eventsPosted} 条；同一 item_id 已合并为一个气泡。`
        return { message: banner }
      }
      if (actionId === 'replay') {
        const before = env.coordinator.counters.eventsPosted
        await b.client.sync()
        banner = `重复回放后服务端事件仍为 ${before} 条，界面气泡不重复。去重计数 ${env.coordinator.counters.eventsDeduped}。`
        return { message: banner }
      }
      return { message: `未知操作 ${actionId}` }
    },
  }
  return runtime
}

async function buildUnknownRuntime(): Promise<Runtime> {
  const env = await createEnvironment()
  const adapter = new ConversationFixtureAdapter({ mode: 'unknown' })
  const a = makeDevice(env, 'device_A', { adapter })
  await a.client.restore()
  const composed = await a.client.composeMessage(
    env.targetThreadId,
    '这条消息已交给 Codex，但回执丢失',
  )
  let banner =
    '来源适配器调用已发生，但回执丢失：气泡保持「结果未确认」，系统不会自动重发。核对回执后才能确认。'
  let replays = 0
  const runtime: Runtime = {
    snapshot: () =>
      buildSnapshot(env, a, {
        selectedThreadId: env.targetThreadId,
        banner,
        canCompose: false,
        replays,
      }),
    async run(actionId) {
      if (actionId === 'reconnect') {
        await a.client.reconnect()
        banner = `重连未触发重发：适配器调用仍为 ${adapter.sendCalls.length} 次，服务端事件 ${env.coordinator.counters.eventsPosted} 条。`
        return { message: banner }
      }
      if (actionId === 'resolve') {
        const status = await a.client.resolveUnknown(composed.itemId)
        banner =
          status === 'confirmed'
            ? `来源适配器查询确认已投递；同一 item_id 合并进镜像，服务端事件 ${env.coordinator.counters.eventsPosted} 条，未重复发送。`
            : `核对后状态为 ${status}；仍保持可查询，不自动重发。`
        return { message: banner }
      }
      if (actionId === 'replay') {
        replays += 1
        await a.client.sync()
        banner = `历史回放 ${replays} 次；已确认气泡不重复。`
        return { message: banner }
      }
      return { message: `未知操作 ${actionId}` }
    },
  }
  return runtime
}

async function buildReadonlyRuntime(): Promise<Runtime> {
  const env = await createEnvironment()
  const b = makeDevice(env, 'device_B')
  await b.client.restore()
  await b.client.sync()
  let banner =
    '来自来源线程的历史与工具结果只读展示。回放、重连和快照恢复都不会再次执行旧工具。'
  let replays = 0
  const runtime: Runtime = {
    snapshot: () =>
      buildSnapshot(env, b, {
        selectedThreadId: env.sourceThreadId,
        banner,
        canCompose: false,
        replays,
      }),
    async run(actionId) {
      if (actionId === 'replay') {
        const items = b.client.renderReadOnlyHistory(env.sourceThreadId)
        replays += 1
        banner = `第 ${replays} 次回放：${items.length} 条历史，工具调用与结果均为只读；适配器调用 ${b.adapter.sendCalls.length} 次，工具执行 0 次。`
        return { message: banner }
      }
      if (actionId === 'reconnect') {
        await b.client.reconnect()
        banner = `重连后历史仍为 ${b.client.getThreadEvents(env.sourceThreadId).length} 条；适配器调用 ${b.adapter.sendCalls.length} 次，工具执行 0 次。`
        return { message: banner }
      }
      return { message: `未知操作 ${actionId}` }
    },
  }
  return runtime
}

async function buildDedupeRuntime(): Promise<Runtime> {
  const env = await createEnvironment()
  const a = makeDevice(env, 'device_A')
  const b = makeDevice(env, 'device_B')
  await a.client.restore()
  await a.client.sync()
  const sent = await a.client.composeMessage(env.targetThreadId, '重连后只显示一次')
  await b.client.restore()
  await b.client.sync()
  const event = a.client.getThreadEvents(env.targetThreadId).find(
    (entry) => entry.item_id === sent.itemId,
  )
  let banner =
    'A 发送的消息已在 B 显示一次。重复来源事件与服务端重放会按 (thread_id, source_event_id) 去重。'
  let replays = 0
  const runtime: Runtime = {
    snapshot: () =>
      buildSnapshot(env, b, {
        selectedThreadId: env.targetThreadId,
        banner,
        canCompose: false,
        replays,
      }),
    async run(actionId) {
      if (actionId === 'replay' && event) {
        replays += 1
        await env.coordinator.transportFor('device_A').postEvent(env.coordinator.workspaceId, {
          workspace_id: event.workspace_id,
          thread_id: event.thread_id,
          source_event_id: event.source_event_id,
          turn_id: event.turn_id,
          item_id: event.item_id,
          kind: event.kind,
          role: event.role,
          content: event.content,
          status: event.status,
          timestamp: event.timestamp,
        })
        await b.client.reconnect()
        banner = `重复提交 ${replays} 次后，B 仍显示 ${b.client.threadView(env.targetThreadId)?.items.length ?? 0} 条目标线程消息；服务端去重 ${env.coordinator.counters.eventsDeduped} 次。`
        return { message: banner }
      }
      if (actionId === 'reconnect') {
        await b.client.reconnect()
        banner = `B 重连后目标线程仍为 ${b.client.threadView(env.targetThreadId)?.items.length ?? 0} 条消息，没有重复气泡。`
        return { message: banner }
      }
      return { message: `未知操作 ${actionId}` }
    },
  }
  return runtime
}

async function buildDeletionRuntime(): Promise<Runtime> {
  const env = await createEnvironment()
  let b = makeDevice(env, 'device_B')
  await b.client.restore()
  await b.client.sync()
  b.client.disconnect()
  const a = makeDevice(env, 'device_A')
  await a.client.restore()
  await a.client.sync()
  const deletion = await a.client.beginDeletion({
    sourceThreadId: env.sourceThreadId,
    targetThreadId: env.targetThreadId,
    targetItemId: env.summaryItemId,
    summaryMarkdown: env.summaryMarkdown,
    deletionId: 'del-demo',
  })
  let progress = await a.client.queryDeletionProgress(deletion.deletionId)
  let banner =
    'A 已保存并校验摘要、确认 t2 已收到摘要，然后登记删除 t1。B 离线，先保留删除标记；B 重连时先应用标记再回放活动线程。'
  let replays = 0
  const runtime: Runtime = {
    snapshot: () =>
      buildSnapshot(env, b, {
        selectedThreadId: env.targetThreadId,
        banner,
        canCompose: false,
        progress,
        replays,
      }),
    async run(actionId) {
      if (actionId === 'reconnect-b') {
        await b.client.reconnect()
        progress = await a.client.queryDeletionProgress(deletion.deletionId)
        banner =
          'B 重连：先应用 t1 删除标记并清理投影与待传项，再恢复 t2；本机回执已提交，A 的进度查询可见。'
        return { message: banner }
      }
      if (actionId === 'restart-b') {
        b = makeDevice(env, 'device_B', { store: b.store })
        await b.client.restore()
        await b.client.sync()
        progress = await a.client.queryDeletionProgress(deletion.deletionId)
        banner =
          'B 重启后删除标记仍在：t1 不复活，t2 摘要仍可读。迟到事件由服务端以 410 拒绝。'
        return { message: banner }
      }
      if (actionId === 'retry-delete') {
        const retry = await a.client.beginDeletion({
          sourceThreadId: env.sourceThreadId,
          targetThreadId: env.targetThreadId,
          targetItemId: env.summaryItemId,
          summaryMarkdown: env.summaryMarkdown,
          deletionId: deletion.deletionId,
        })
        banner = `同一删除 ID 重试返回原结果 seq ${retry.serverSeq}；服务端删除记录仍为 ${env.coordinator.counters.deletionsRegistered} 条。`
        return { message: banner }
      }
      if (actionId === 'late-event') {
        try {
          await env.coordinator.transportFor('device_B').postEvent(env.coordinator.workspaceId, {
            workspace_id: env.coordinator.workspaceId,
            thread_id: env.sourceThreadId,
            source_event_id: 'device_B:t1:late-demo',
            turn_id: 'device_B:t1:late-turn',
            item_id: 'late-demo',
            kind: 'message',
            role: 'user',
            content: '迟到消息',
            status: 'completed',
            timestamp: FIXED_NOW,
          } satisfies ConversationEventInput)
          banner = '意外：迟到事件未被拒绝。'
        } catch (error) {
          banner = `迟到事件被拒绝：${toMessage(error)}；旧线程保持删除。拒绝计数 ${env.coordinator.counters.lateEventsRejected}。`
        }
        return { message: banner }
      }
      return { message: `未知操作 ${actionId}` }
    },
  }
  return runtime
}

interface ScenarioDefinition {
  id: string
  title: string
  summary: string
  expectations: string[]
  actions: ConversationDemoAction[]
  build: () => Promise<Runtime>
  draft?: string
}

const definitions: ScenarioDefinition[] = [
  {
    id: 'offline-bubble',
    title: '断网发送：气泡立即显示',
    summary:
      'B 断开协调服务后发送消息。前端先生成稳定 item_id 并立即显示气泡；持久化成功后保持待发，重连只投递一次。',
    expectations: [
      '气泡在等待持久化之前就出现在线程中',
      '离线时不调用来源适配器，也不写入服务端事件',
      '重连后同一 item_id 只投递一次，确认后合并为一个气泡',
    ],
    actions: [
      { id: 'send', label: '发送草稿', hint: '离线发送，观察立即气泡' },
      { id: 'reconnect', label: 'B 重连', hint: '补发并显示确认状态' },
      { id: 'replay', label: '重复回放', hint: '验证不会产生重复气泡' },
    ],
    build: buildOfflineBubbleRuntime,
  },
  {
    id: 'unknown-outcome',
    title: '结果未确认：不自动重发',
    summary:
      '消息已经交给 Codex，但回执丢失。气泡保持 unknown；重连不会自动重发，只有核对来源适配器回执后才确认。',
    expectations: [
      'unknown 状态可查询且不会自动重发',
      '核对回执确认后，同一 item_id 合并，服务端只有一条事件',
      '确认前不把消息误报为已发送或待发送',
    ],
    actions: [
      { id: 'reconnect', label: '重连', hint: '确认不会自动重发' },
      { id: 'resolve', label: '核对来源回执', hint: '查询适配器并合并镜像' },
      { id: 'replay', label: '回放历史', hint: '确认气泡不重复' },
    ],
    build: buildUnknownRuntime,
  },
  {
    id: 'readonly-history',
    title: '历史只读：旧工具不执行',
    summary:
      '来源线程包含工具调用与工具结果。桌面端只展示允许字段；重连、历史回放和快照恢复都不会再次调用工具。',
    expectations: [
      '工具调用与工具结果均标记只读，没有执行入口',
      '回放与重连不调用来源适配器，工具执行次数为 0',
      '重复回放后历史条目不重复',
    ],
    actions: [
      { id: 'replay', label: '回放只读历史', hint: '渲染两次并检查执行次数' },
      { id: 'reconnect', label: 'B 重连', hint: '恢复事件流后仍只读' },
    ],
    build: buildReadonlyRuntime,
  },
  {
    id: 'dedupe',
    title: '重连去重：同一事件只显示一次',
    summary:
      '来源事件 ID 在线程内稳定。重复提交与服务端重放都按 (thread_id, source_event_id) 去重，界面不会出现重复气泡。',
    expectations: [
      '重复来源事件返回原序号',
      'B 重连或重复拉取后仍只有一条消息',
      '本机确认气泡与服务端回显按 item_id 合并',
    ],
    actions: [
      { id: 'replay', label: '重复提交并重连', hint: '验证服务端去重' },
      { id: 'reconnect', label: 'B 重连', hint: '再次拉取历史' },
    ],
    build: buildDedupeRuntime,
  },
  {
    id: 'deletion-progress',
    title: '摘要转入与离线删除',
    summary:
      'A 先保存并校验 Markdown 摘要，确认 t2 已收到摘要事件，再删除 t1。B 离线时保留删除标记；重连先应用标记，再恢复活动线程。',
    expectations: [
      '摘要哈希与目标线程已提交内容一致后才请求删除',
      'B 重连按“先墓碑、后活动线程”顺序恢复，待传项被清理',
      '重启后 t1 不复活，t2 摘要仍可读，删除回执可查询',
    ],
    actions: [
      { id: 'reconnect-b', label: 'B 重连并回执', hint: '先应用删除标记' },
      { id: 'restart-b', label: 'B 重启', hint: '验证删除标记持久化' },
      { id: 'retry-delete', label: '重复删除 ID', hint: '验证幂等原回执' },
      { id: 'late-event', label: '发送迟到事件', hint: '验证服务端 410' },
    ],
    build: buildDeletionRuntime,
  },
]

async function initialize(): Promise<void> {
  if (state.ready) return
  try {
    for (const definition of definitions) {
      const runtime = await definition.build()
      runtimes.set(definition.id, runtime)
      state.scenarios.push({
        id: definition.id,
        title: definition.title,
        summary: definition.summary,
        expectations: definition.expectations,
        actions: definition.actions,
        snapshot: runtime.snapshot(),
      })
    }
    state.selectedId = state.scenarios[0]?.id ?? ''
    state.threadId = state.scenarios[0]?.snapshot.selectedThreadId ?? ''
    state.ready = true
  } catch (error) {
    state.error = `固定样例初始化失败：${toMessage(error)}`
  }
}

export function useConversationDemo() {
  if (!readyPromise) readyPromise = initialize()
  return {
    state,
    selected,
    snapshot,
    selectedThread,
    readyPromise,
    selectScenario(id: string): void {
      state.selectedId = id
      state.message = ''
      state.threadId = selected.value?.snapshot.selectedThreadId ?? ''
    },
    selectThread(id: string): void {
      state.threadId = id
    },
    setDraft(value: string): void {
      state.draft = value
    },
    async runAction(actionId: string): Promise<void> {
      const scenario = selected.value
      const runtime = scenario ? runtimes.get(scenario.id) : undefined
      if (!scenario || !runtime || state.busy) return
      state.busy = true
      state.message = ''
      try {
        const result = await runtime.run(actionId, state.draft)
        scenario.snapshot = runtime.snapshot()
        state.threadId = scenario.snapshot.selectedThreadId
        state.message = result.message
        if (result.clearDraft) state.draft = ''
      } catch (error) {
        state.message = `操作失败：${toMessage(error)}`
      } finally {
        state.busy = false
      }
    },
  }
}
