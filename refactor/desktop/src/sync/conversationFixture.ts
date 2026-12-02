/**
 * P2 固定样例与双客户端验收使用的内存替身。
 *
 * 只实现 `refactor/docs/P2会话同步协议.md` 中桌面端验收需要的语义：
 * 事件去重与线程序号、删除标记、摘要哈希核对、幂等删除与设备回执。
 * 它不是 B2 Go/PostgreSQL 服务的实现，也不作为服务端交付物。
 */

import {
  ConversationProtocolError,
  type ConversationAdapter,
  type ConversationAdapterReceipt,
  type ConversationDeletionAck,
  type ConversationDeletionDeviceProgress,
  type ConversationDeletionProgress,
  type ConversationDeletionReceipt,
  type ConversationDeletionRecord,
  type ConversationDeletionRequest,
  type ConversationEvent,
  type ConversationEventInput,
  type ConversationEventKind,
  type ConversationEventsPage,
  type ConversationListResult,
  type ConversationOutboxRecord,
  type ConversationOutboxStore,
  type ConversationThread,
  type ConversationTombstone,
  type ConversationTransport,
} from './conversation.js'
import { sha256Hex } from './digest.js'

const EVENT_KINDS: ConversationEventKind[] = [
  'message',
  'tool_call',
  'tool_result',
  'approval',
  'turn_status',
]

function cloneEvent<T extends ConversationEventInput>(event: T): T {
  return { ...event }
}

function sameEventContent(a: ConversationEventInput, b: ConversationEventInput): boolean {
  return (
    a.workspace_id === b.workspace_id &&
    a.thread_id === b.thread_id &&
    a.source_event_id === b.source_event_id &&
    a.turn_id === b.turn_id &&
    a.item_id === b.item_id &&
    a.kind === b.kind &&
    a.role === b.role &&
    a.content === b.content &&
    a.status === b.status &&
    a.timestamp === b.timestamp
  )
}

function cloneOutbox(record: ConversationOutboxRecord): ConversationOutboxRecord {
  return { ...record, event: cloneEvent(record.event) }
}

function cloneDeletion(record: ConversationDeletionRecord): ConversationDeletionRecord {
  return { ...record, acks: record.acks.map((ack) => ({ ...ack })) }
}

function cloneTombstone(tombstone: ConversationTombstone): ConversationTombstone {
  return { ...tombstone }
}

/**
 * 固定样例的 SQLite 替身。failNextOutboxSave 用于测试「持久化失败留住输入」。
 */
export class MemoryConversationStore implements ConversationOutboxStore {
  readonly outbox = new Map<string, ConversationOutboxRecord>()
  readonly deletions = new Map<string, ConversationDeletionRecord>()
  readonly tombstones = new Map<string, ConversationTombstone>()
  readonly summaries = new Map<string, string>()
  readonly clearedThreads: string[] = []
  failNextOutboxSave = false
  failSummaryVerify = false

  async saveOutbox(record: ConversationOutboxRecord): Promise<void> {
    if (this.failNextOutboxSave) {
      this.failNextOutboxSave = false
      throw new Error('fixture sqlite: outbox write failed')
    }
    this.outbox.set(record.itemId, cloneOutbox(record))
  }

  async deleteOutbox(itemId: string): Promise<void> {
    this.outbox.delete(itemId)
  }

  async loadOutbox(): Promise<ConversationOutboxRecord[]> {
    return [...this.outbox.values()].map(cloneOutbox)
  }

  async saveDeletion(record: ConversationDeletionRecord): Promise<void> {
    this.deletions.set(record.deletionId, cloneDeletion(record))
  }

  async loadDeletions(): Promise<ConversationDeletionRecord[]> {
    return [...this.deletions.values()].map(cloneDeletion)
  }

  async saveTombstone(tombstone: ConversationTombstone): Promise<void> {
    this.tombstones.set(tombstone.thread_id, cloneTombstone(tombstone))
  }

  async loadTombstones(): Promise<ConversationTombstone[]> {
    return [...this.tombstones.values()].map(cloneTombstone)
  }

  async writeSummary(deletionId: string, markdown: string): Promise<string> {
    this.summaries.set(deletionId, markdown)
    return `fixture://summaries/${deletionId}.md`
  }

  async verifySummary(deletionId: string, sha256: string): Promise<boolean> {
    if (this.failSummaryVerify) return false
    const markdown = this.summaries.get(deletionId)
    if (markdown === undefined) return false
    return (await sha256Hex(markdown)) === sha256
  }

  async clearThread(threadId: string): Promise<void> {
    this.clearedThreads.push(threadId)
  }
}

interface FixtureThreadRecord {
  thread: ConversationThread
  events: ConversationEvent[]
  deleted: boolean
  tombstone?: ConversationTombstone
}

interface FixtureDeletionRecord {
  threadId: string
  request: ConversationDeletionRequest
  receipt: ConversationDeletionReceipt
  acks: Map<string, number>
}

export interface ConversationFixtureCounters {
  eventsPosted: number
  eventsDeduped: number
  lateEventsRejected: number
  deletionsRegistered: number
  deletionAcks: number
}

/**
 * 内存协调服务替身：按线程分配序号、同 ID 同内容幂等、删除后 410。
 */
export class ConversationFixtureCoordinator {
  readonly workspaceId: string
  readonly counters: ConversationFixtureCounters = {
    eventsPosted: 0,
    eventsDeduped: 0,
    lateEventsRejected: 0,
    deletionsRegistered: 0,
    deletionAcks: 0,
  }

  private readonly nowFn: () => number
  private readonly deviceIds: string[]
  private readonly threads = new Map<string, FixtureThreadRecord>()
  private readonly eventIndex = new Map<string, ConversationEvent>()
  private readonly tombstones = new Map<string, ConversationTombstone>()
  private readonly deletions = new Map<string, FixtureDeletionRecord>()
  private deletionSeq = 0

  /** 模拟「事务已提交但响应丢失」。 */
  loseNextPostEventResponse = false

  constructor(options: { workspaceId?: string; now?: () => number; deviceIds?: string[] } = {}) {
    this.workspaceId = options.workspaceId ?? 'workspace_W'
    this.nowFn = options.now ?? (() => Math.floor(Date.now() / 1000))
    this.deviceIds = options.deviceIds ?? ['device_A', 'device_B']
  }

  now(): number {
    return this.nowFn()
  }

  transportFor(deviceId: string): ConversationTransport {
    if (!this.deviceIds.includes(deviceId)) this.deviceIds.push(deviceId)
    return {
      listConversations: (workspaceId) => this.listConversations(deviceId, workspaceId),
      pullEvents: (workspaceId, threadId, afterSeq, limit) =>
        this.pullEvents(deviceId, workspaceId, threadId, afterSeq, limit),
      postEvent: (workspaceId, event) => this.postEvent(deviceId, workspaceId, event),
      requestDeletion: (workspaceId, threadId, request) =>
        this.requestDeletion(deviceId, workspaceId, threadId, request),
      ackDeletion: (workspaceId, threadId, deletionId) =>
        this.ackDeletion(deviceId, workspaceId, threadId, deletionId),
      listDeletionProgress: (workspaceId, threadId) =>
        this.listDeletionProgress(deviceId, workspaceId, threadId),
    }
  }

  ensureThread(threadId: string, title: string): ConversationThread {
    const existing = this.threads.get(threadId)
    if (existing) return { ...existing.thread }
    const at = this.nowFn()
    const thread: ConversationThread = {
      thread_id: threadId,
      title,
      created_at: at,
      updated_at: at,
    }
    this.threads.set(threadId, { thread, events: [], deleted: false })
    return { ...thread }
  }

  /** 固定样例播种：不改变计数和响应丢失标记。 */
  seedEvent(event: ConversationEventInput): ConversationEvent {
    this.validateEvent(event)
    const record = this.threads.get(event.thread_id) ?? this.ensureThreadRecord(event)
    if (record.deleted) {
      throw new ConversationProtocolError(410, 'thread_deleted', 'thread is tombstoned')
    }
    const key = `${event.thread_id}\u0000${event.source_event_id}`
    const existing = this.eventIndex.get(key)
    if (existing) {
      if (!sameEventContent(existing, event)) {
        throw new ConversationProtocolError(
          409,
          'event_id_conflict',
          `source event ${event.source_event_id} already has different content`,
        )
      }
      return { ...existing }
    }
    const stored: ConversationEvent = {
      ...cloneEvent(event),
      seq: record.events.length + 1,
    }
    record.events.push(stored)
    record.thread.updated_at = Math.max(record.thread.updated_at, stored.timestamp)
    if (record.thread.title === record.thread.thread_id && stored.kind === 'message') {
      record.thread.title = stored.content.split(/\r?\n/, 1)[0]?.slice(0, 24) || record.thread.title
    }
    this.eventIndex.set(key, stored)
    return { ...stored }
  }

  async listConversations(
    deviceId: string,
    workspaceId: string,
  ): Promise<ConversationListResult> {
    void deviceId
    this.assertWorkspace(workspaceId)
    return {
      conversations: [...this.threads.values()]
        .filter((entry) => !entry.deleted)
        .map((entry) => ({ ...entry.thread })),
      tombstones: [...this.tombstones.values()].map(cloneTombstone),
    }
  }

  async pullEvents(
    deviceId: string,
    workspaceId: string,
    threadId: string,
    afterSeq: number,
    limit = 100,
  ): Promise<ConversationEventsPage> {
    void deviceId
    this.assertWorkspace(workspaceId)
    const record = this.threads.get(threadId)
    if (!record) throw new ConversationProtocolError(404, 'thread_not_found', `unknown thread ${threadId}`)
    if (record.deleted) {
      throw new ConversationProtocolError(410, 'thread_deleted', `thread ${threadId} is deleted`)
    }
    const events = record.events
      .filter((event) => event.seq > afterSeq)
      .sort((a, b) => a.seq - b.seq)
    const page = events.slice(0, limit)
    return {
      events: page.map((event) => ({ ...event })),
      head_seq: record.events.reduce((max, event) => Math.max(max, event.seq), 0),
      has_more: events.length > page.length,
    }
  }

  async postEvent(
    deviceId: string,
    workspaceId: string,
    event: ConversationEventInput,
  ): Promise<ConversationEvent> {
    void deviceId
    this.assertWorkspace(workspaceId)
    this.validateEvent(event)
    const record = this.threads.get(event.thread_id) ?? this.ensureThreadRecord(event)
    if (record.deleted) {
      this.counters.lateEventsRejected += 1
      throw new ConversationProtocolError(
        410,
        'thread_deleted',
        `thread ${event.thread_id} already has a deletion tombstone`,
      )
    }
    const key = `${event.thread_id}\u0000${event.source_event_id}`
    const existing = this.eventIndex.get(key)
    if (existing) {
      if (!sameEventContent(existing, event)) {
        throw new ConversationProtocolError(
          409,
          'event_id_conflict',
          `source event ${event.source_event_id} already has different content`,
        )
      }
      this.counters.eventsDeduped += 1
      return { ...existing }
    }
    const stored: ConversationEvent = {
      ...cloneEvent(event),
      seq: record.events.length + 1,
    }
    record.events.push(stored)
    record.thread.updated_at = Math.max(record.thread.updated_at, stored.timestamp)
    if (record.thread.title === record.thread.thread_id && stored.kind === 'message') {
      record.thread.title = stored.content.split(/\r?\n/, 1)[0]?.slice(0, 24) || record.thread.title
    }
    this.eventIndex.set(key, stored)
    this.counters.eventsPosted += 1
    if (this.loseNextPostEventResponse) {
      this.loseNextPostEventResponse = false
      throw new ConversationProtocolError(
        0,
        'network_lost',
        'event committed but response was lost',
        { retryable: true },
      )
    }
    return { ...stored }
  }

  async requestDeletion(
    deviceId: string,
    workspaceId: string,
    threadId: string,
    request: ConversationDeletionRequest,
  ): Promise<ConversationDeletionReceipt> {
    void deviceId
    this.assertWorkspace(workspaceId)
    if (request.workspace_id !== this.workspaceId) {
      throw new ConversationProtocolError(403, 'forbidden', 'deletion workspace mismatch')
    }
    const existing = this.deletions.get(request.deletion_id)
    if (existing) {
      const same =
        existing.threadId === threadId &&
        existing.request.summary_sha256 === request.summary_sha256 &&
        existing.request.target_thread_id === request.target_thread_id &&
        existing.request.target_item_id === request.target_item_id
      if (!same) {
        throw new ConversationProtocolError(
          409,
          'deletion_id_conflict',
          `deletion ${request.deletion_id} already has different parameters`,
        )
      }
      return { ...existing.receipt, replayed: true }
    }
    if (threadId === request.target_thread_id) {
      throw new ConversationProtocolError(
        400,
        'deletion_target_invalid',
        'target and source threads must differ',
      )
    }
    const source = this.threads.get(threadId)
    if (!source) throw new ConversationProtocolError(404, 'thread_not_found', `unknown thread ${threadId}`)
    if (source.deleted) {
      throw new ConversationProtocolError(410, 'thread_deleted', `thread ${threadId} is already deleted`)
    }
    const target = this.threads.get(request.target_thread_id)
    if (!target || target.deleted) {
      throw new ConversationProtocolError(
        409,
        'target_thread_missing',
        `target thread ${request.target_thread_id} is unavailable`,
      )
    }
    const summary = await this.findCommittedSummary(
      target,
      request.target_item_id,
      request.summary_sha256,
    )
    if (!summary) {
      throw new ConversationProtocolError(
        409,
        'summary_mismatch',
        'target thread has no committed summary event with the requested hash',
      )
    }
    this.deletionSeq += 1
    const seq = this.deletionSeq
    const tombstone: ConversationTombstone = {
      thread_id: threadId,
      deletion_id: request.deletion_id,
      seq,
      summary_sha256: request.summary_sha256,
      target_thread_id: request.target_thread_id,
      target_item_id: request.target_item_id,
    }
    this.tombstones.set(threadId, tombstone)
    source.deleted = true
    source.tombstone = tombstone
    source.events = []
    const receipt: ConversationDeletionReceipt = {
      ...tombstone,
      replayed: false,
    }
    this.deletions.set(request.deletion_id, {
      threadId,
      request: { ...request },
      receipt,
      acks: new Map(),
    })
    this.counters.deletionsRegistered += 1
    return { ...receipt }
  }

  async ackDeletion(
    deviceId: string,
    workspaceId: string,
    threadId: string,
    deletionId: string,
  ): Promise<ConversationDeletionAck> {
    this.assertWorkspace(workspaceId)
    const record = this.deletions.get(deletionId)
    if (!record || record.threadId !== threadId) {
      throw new ConversationProtocolError(404, 'deletion_not_found', `unknown deletion ${deletionId}`)
    }
    if (!this.deviceIds.includes(deviceId)) this.deviceIds.push(deviceId)
    let ackedAt = record.acks.get(deviceId)
    if (ackedAt === undefined) {
      ackedAt = this.nowFn()
      record.acks.set(deviceId, ackedAt)
      this.counters.deletionAcks += 1
    }
    return {
      workspace_id: this.workspaceId,
      thread_id: threadId,
      deletion_id: deletionId,
      device_id: deviceId,
      acked: true,
      acked_at: ackedAt,
    }
  }

  async listDeletionProgress(
    deviceId: string,
    workspaceId: string,
    threadId: string,
  ): Promise<ConversationDeletionProgress[]> {
    void deviceId
    this.assertWorkspace(workspaceId)
    const result: ConversationDeletionProgress[] = []
    for (const [deletionId, record] of this.deletions) {
      if (record.threadId !== threadId) continue
      const devices: ConversationDeletionDeviceProgress[] = this.deviceIds.map((id) => {
        const ackedAt = record.acks.get(id)
        return {
          device_id: id,
          acked: ackedAt !== undefined,
          acked_at: ackedAt ?? null,
        }
      })
      result.push({
        thread_id: threadId,
        deletion_id: deletionId,
        seq: record.receipt.seq,
        summary_sha256: record.request.summary_sha256,
        target_thread_id: record.request.target_thread_id,
        target_item_id: record.request.target_item_id,
        devices,
      })
    }
    return result
  }

  snapshot(): Record<string, unknown> {
    return {
      workspace_id: this.workspaceId,
      counters: { ...this.counters },
      threads: [...this.threads.values()].map((entry) => ({
        thread_id: entry.thread.thread_id,
        title: entry.thread.title,
        deleted: entry.deleted,
        head_seq: entry.events.reduce((max, event) => Math.max(max, event.seq), 0),
        event_count: entry.events.length,
      })),
      tombstones: [...this.tombstones.values()].map(cloneTombstone),
      deletions: [...this.deletions.values()].map((record) => ({
        thread_id: record.threadId,
        deletion_id: record.request.deletion_id,
        seq: record.receipt.seq,
        summary_sha256: record.request.summary_sha256,
        target_thread_id: record.request.target_thread_id,
        target_item_id: record.request.target_item_id,
        acks: Object.fromEntries(record.acks),
      })),
    }
  }

  private assertWorkspace(workspaceId: string): void {
    if (workspaceId !== this.workspaceId) {
      throw new ConversationProtocolError(403, 'forbidden', `unknown workspace ${workspaceId}`)
    }
  }

  private validateEvent(event: ConversationEventInput): void {
    if (event.workspace_id !== this.workspaceId) {
      throw new ConversationProtocolError(403, 'forbidden', 'event workspace mismatch')
    }
    for (const field of [
      'thread_id',
      'source_event_id',
      'turn_id',
      'item_id',
      'role',
      'content',
      'status',
    ] as const) {
      if (typeof event[field] !== 'string' || event[field].length === 0) {
        throw new ConversationProtocolError(400, 'invalid_event', `missing ${field}`)
      }
    }
    if (!EVENT_KINDS.includes(event.kind)) {
      throw new ConversationProtocolError(400, 'invalid_event', `unknown kind ${event.kind}`)
    }
    if (!Number.isInteger(event.timestamp) || event.timestamp <= 0) {
      throw new ConversationProtocolError(400, 'invalid_event', 'timestamp must be a positive integer')
    }
  }

  private ensureThreadRecord(event: ConversationEventInput): FixtureThreadRecord {
    const at = event.timestamp
    const thread: ConversationThread = {
      thread_id: event.thread_id,
      title: event.thread_id,
      created_at: at,
      updated_at: at,
    }
    const record: FixtureThreadRecord = { thread, events: [], deleted: false }
    this.threads.set(event.thread_id, record)
    return record
  }

  private async findCommittedSummary(
    target: FixtureThreadRecord,
    targetItemId: string,
    summarySha256: string,
  ): Promise<ConversationEvent | undefined> {
    for (const event of target.events) {
      if (event.item_id !== targetItemId || event.kind !== 'message') continue
      if ((await sha256Hex(event.content)) === summarySha256) return event
    }
    return undefined
  }
}

export type ConversationFixtureAdapterMode =
  | 'confirm'
  | 'not-sent'
  | 'unknown'
  | 'throw-after-deliver'

/**
 * 来源 Codex 适配器替身。unknown 模式表示调用已发生但回执丢失。
 */
export class ConversationFixtureAdapter implements ConversationAdapter {
  readonly sendCalls: ConversationEventInput[] = []
  readonly delivered = new Map<string, ConversationEventInput>()
  lookupCalls = 0
  mode: ConversationFixtureAdapterMode

  constructor(options: { mode?: ConversationFixtureAdapterMode } = {}) {
    this.mode = options.mode ?? 'confirm'
  }

  async send(event: ConversationEventInput): Promise<ConversationAdapterReceipt> {
    this.sendCalls.push(cloneEvent(event))
    switch (this.mode) {
      case 'not-sent':
        return { delivery: 'not-sent', detail: 'fixture: adapter confirms not delivered' }
      case 'unknown':
        this.delivered.set(event.item_id, cloneEvent(event))
        return { delivery: 'unknown', detail: 'fixture: adapter receipt lost' }
      case 'throw-after-deliver':
        this.delivered.set(event.item_id, cloneEvent(event))
        throw new Error('fixture: adapter timeout after dispatch')
      case 'confirm':
      default:
        this.delivered.set(event.item_id, cloneEvent(event))
        return {
          delivery: 'confirmed',
          event: cloneEvent(event),
          detail: 'fixture: adapter confirmed',
        }
    }
  }

  async lookup(
    threadId: string,
    itemId: string,
  ): Promise<ConversationAdapterReceipt | null> {
    void threadId
    this.lookupCalls += 1
    const event = this.delivered.get(itemId)
    if (!event) return { delivery: 'not-sent', detail: 'fixture: no delivery record' }
    return { delivery: 'confirmed', event: cloneEvent(event), detail: 'fixture: lookup confirmed' }
  }
}

export const SAMPLE_SUMMARY_MARKDOWN = [
  '# 摘要：登录修复',
  '',
  '- 已运行单元测试：3 passed, 0 failed',
  '- 修复已合入 main，待主会话继续验收',
].join('\n')

export interface ConversationSampleEnvironment {
  coordinator: ConversationFixtureCoordinator
  sourceThreadId: string
  targetThreadId: string
  summaryItemId: string
  summaryMarkdown: string
  summarySha256: string
}

/**
 * 固定样例：t1 含消息与工具历史，t2 含一条已提交摘要。
 * 双端验收与界面演示都从这里取同一组字节。
 */
export async function createConversationSampleEnvironment(options: {
  workspaceId?: string
  now?: () => number
} = {}): Promise<ConversationSampleEnvironment> {
  const coordinator = new ConversationFixtureCoordinator({
    workspaceId: options.workspaceId ?? 'workspace_W',
    ...(options.now ? { now: options.now } : {}),
    deviceIds: ['device_A', 'device_B'],
  })
  const workspaceId = coordinator.workspaceId
  const sourceThreadId = 'thread_t1'
  const targetThreadId = 'thread_t2'
  const summaryItemId = 'summary-1'
  const summaryMarkdown = SAMPLE_SUMMARY_MARKDOWN
  const summarySha256 = await sha256Hex(summaryMarkdown)
  const t0 = options.now ? options.now() : 1795350000

  coordinator.ensureThread(sourceThreadId, '来源线程 t1')
  coordinator.seedEvent({
    workspace_id: workspaceId,
    thread_id: sourceThreadId,
    source_event_id: 'device_A:t1:1',
    turn_id: 'device_A:t1:turn-1',
    item_id: 't1-user-1',
    kind: 'message',
    role: 'user',
    content: '修复登录问题',
    status: 'completed',
    timestamp: t0 + 1,
  })
  coordinator.seedEvent({
    workspace_id: workspaceId,
    thread_id: sourceThreadId,
    source_event_id: 'device_A:t1:2',
    turn_id: 'device_A:t1:turn-1',
    item_id: 't1-tool-1',
    kind: 'tool_call',
    role: 'assistant',
    content: '运行单元测试（只读展示，不重新执行）',
    status: 'completed',
    timestamp: t0 + 2,
  })
  coordinator.seedEvent({
    workspace_id: workspaceId,
    thread_id: sourceThreadId,
    source_event_id: 'device_A:t1:3',
    turn_id: 'device_A:t1:turn-1',
    item_id: 't1-tool-result-1',
    kind: 'tool_result',
    role: 'tool',
    content: '3 passed, 0 failed',
    status: 'completed',
    timestamp: t0 + 3,
  })
  coordinator.seedEvent({
    workspace_id: workspaceId,
    thread_id: sourceThreadId,
    source_event_id: 'device_A:t1:4',
    turn_id: 'device_A:t1:turn-1',
    item_id: 't1-assistant-1',
    kind: 'message',
    role: 'assistant',
    content: '测试通过，准备转入主会话',
    status: 'completed',
    timestamp: t0 + 4,
  })
  coordinator.ensureThread(targetThreadId, '主线程 t2')
  coordinator.seedEvent({
    workspace_id: workspaceId,
    thread_id: targetThreadId,
    source_event_id: 'device_A:t2:1',
    turn_id: 'device_A:t2:turn-1',
    item_id: 't2-user-1',
    kind: 'message',
    role: 'user',
    content: '继续验收登录修复',
    status: 'completed',
    timestamp: t0 + 10,
  })
  coordinator.seedEvent({
    workspace_id: workspaceId,
    thread_id: targetThreadId,
    source_event_id: 'device_A:t2:summary',
    turn_id: 'device_A:t2:turn-1',
    item_id: summaryItemId,
    kind: 'message',
    role: 'user',
    content: summaryMarkdown,
    status: 'completed',
    timestamp: t0 + 11,
  })
  return {
    coordinator,
    sourceThreadId,
    targetThreadId,
    summaryItemId,
    summaryMarkdown,
    summarySha256,
  }
}
