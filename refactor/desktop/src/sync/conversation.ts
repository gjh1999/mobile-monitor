/**
 * P2 会话同步的前端共享状态模型。
 *
 * 依据 `refactor/docs/P2会话同步协议.md`（冻结输入 fdb58bd2）实现：
 * - 会话镜像、按 `(thread_id, source_event_id)` 去重、按线程序号排序；
 * - 本机发送气泡 pending / dispatching / unknown / confirmed；
 * - 摘要 Markdown 保存校验、转入目标线程确认、删除进度与设备回执；
 * - 历史工具与审批只读展示，回放不触发任何执行。
 *
 * 本文件是固定样例、界面和 Node 验收共用的状态模型，不是 A2 Rust outbox
 * 或 B2 Go 服务的替代实现。真实联调时由 A2/B2 在相同语义下提供持久化与接口。
 */

import { sha256Hex } from './digest.js'

export type ConversationEventKind =
  | 'message'
  | 'tool_call'
  | 'tool_result'
  | 'approval'
  | 'turn_status'

export const CONVERSATION_KIND_LABELS: Record<ConversationEventKind, string> = {
  message: '消息',
  tool_call: '工具调用',
  tool_result: '工具结果',
  approval: '审批',
  turn_status: '轮次状态',
}

/** 本机气泡生命周期，对应协议 P2「本机发消息」。 */
export type ConversationSendStatus =
  | 'pending'
  | 'dispatching'
  | 'unknown'
  | 'confirmed'

export const CONVERSATION_SEND_LABELS: Record<ConversationSendStatus, string> = {
  pending: '待发送',
  dispatching: '发送中',
  unknown: '结果未确认',
  confirmed: '已确认',
}

export type ConversationDeletionStage =
  | 'summary-saved'
  | 'summary-verified'
  | 'target-confirmed'
  | 'deletion-requested'
  | 'deletion-registered'
  | 'local-cleaned'
  | 'acknowledged'

export const CONVERSATION_DELETION_STAGE_LABELS: Record<
  ConversationDeletionStage,
  string
> = {
  'summary-saved': '摘要已保存',
  'summary-verified': '摘要校验通过',
  'target-confirmed': '目标线程摘要已确认',
  'deletion-requested': '删除请求已发出',
  'deletion-registered': '删除标记已登记',
  'local-cleaned': '本机投影与待传项已清理',
  acknowledged: '本机回执已提交',
}

/** 协议 `POST /api/v1/conversations/events` 的请求字段。 */
export interface ConversationEventInput {
  workspace_id: string
  thread_id: string
  source_event_id: string
  turn_id: string
  item_id: string
  kind: ConversationEventKind
  role: string
  content: string
  status: string
  timestamp: number
}

/** 服务端为线程分配序号后的事件。 */
export interface ConversationEvent extends ConversationEventInput {
  seq: number
}

export interface ConversationThread {
  thread_id: string
  title: string
  created_at: number
  updated_at: number
}

export interface ConversationTombstone {
  thread_id: string
  deletion_id: string
  seq: number
  summary_sha256: string
  target_thread_id: string
  target_item_id: string
}

export interface ConversationListResult {
  conversations: ConversationThread[]
  tombstones: ConversationTombstone[]
}

export interface ConversationEventsPage {
  events: ConversationEvent[]
  head_seq: number
  has_more: boolean
}

export interface ConversationDeletionRequest {
  workspace_id: string
  deletion_id: string
  summary_sha256: string
  target_thread_id: string
  target_item_id: string
}

export interface ConversationDeletionReceipt {
  thread_id: string
  deletion_id: string
  seq: number
  summary_sha256: string
  target_thread_id: string
  target_item_id: string
  replayed: boolean
}

export interface ConversationDeletionAck {
  workspace_id: string
  thread_id: string
  deletion_id: string
  device_id: string
  acked: boolean
  acked_at: number | null
}

export interface ConversationDeletionDeviceProgress {
  device_id: string
  acked: boolean
  acked_at: number | null
}

export interface ConversationDeletionProgress {
  thread_id: string
  deletion_id: string
  seq: number
  summary_sha256: string
  target_thread_id: string
  target_item_id: string
  devices: ConversationDeletionDeviceProgress[]
}

/**
 * 前端依赖的会话传输契约。真实实现由 A2/B2 的 Rust/Tauri 命令或 HTTP
 * 适配层提供；固定样例使用 conversationFixture.ts 的内存替身。
 */
export interface ConversationTransport {
  listConversations(workspaceId: string): Promise<ConversationListResult>
  pullEvents(
    workspaceId: string,
    threadId: string,
    afterSeq: number,
    limit?: number,
  ): Promise<ConversationEventsPage>
  postEvent(
    workspaceId: string,
    event: ConversationEventInput,
  ): Promise<ConversationEvent>
  requestDeletion(
    workspaceId: string,
    threadId: string,
    request: ConversationDeletionRequest,
  ): Promise<ConversationDeletionReceipt>
  ackDeletion(
    workspaceId: string,
    threadId: string,
    deletionId: string,
  ): Promise<ConversationDeletionAck>
  listDeletionProgress(
    workspaceId: string,
    threadId: string,
    deletionId: string,
  ): Promise<ConversationDeletionProgress[]>
}

/** 来源本机 Codex 适配器边界（A2/负责人实现）。 */
export type ConversationAdapterReceipt =
  | { delivery: 'confirmed'; event?: ConversationEventInput; detail?: string }
  | { delivery: 'not-sent'; detail?: string }
  | { delivery: 'unknown'; detail?: string }

export interface ConversationAdapter {
  send(event: ConversationEventInput): Promise<ConversationAdapterReceipt>
  lookup(threadId: string, itemId: string): Promise<ConversationAdapterReceipt | null>
}

export interface ConversationOutboxRecord {
  itemId: string
  threadId: string
  event: ConversationEventInput
  status: ConversationSendStatus
  persisted: boolean
  posted: boolean
  delivery: 'queued' | 'not-sent' | 'unknown' | 'confirmed'
  detail?: string
  error?: string
  createdAt: number
  updatedAt: number
}

export interface ConversationDeletionRecord {
  deletionId: string
  threadId: string
  targetThreadId: string
  targetItemId: string
  summaryMarkdown: string
  summarySha256: string
  summaryPath?: string
  stage: ConversationDeletionStage
  serverSeq?: number
  ackState: 'pending' | 'acked'
  acks: ConversationDeletionDeviceProgress[]
  error?: string
  createdAt: number
  updatedAt: number
}

/** 固定样例与真实入口共用的本机持久化边界（A2 SQLite 实现）。 */
export interface ConversationOutboxStore {
  saveOutbox(record: ConversationOutboxRecord): Promise<void>
  deleteOutbox(itemId: string): Promise<void>
  loadOutbox(): Promise<ConversationOutboxRecord[]>
  saveDeletion(record: ConversationDeletionRecord): Promise<void>
  loadDeletions(): Promise<ConversationDeletionRecord[]>
  saveTombstone(tombstone: ConversationTombstone): Promise<void>
  loadTombstones(): Promise<ConversationTombstone[]>
  writeSummary(deletionId: string, markdown: string): Promise<string>
  verifySummary(deletionId: string, sha256: string): Promise<boolean>
  clearThread(threadId: string): Promise<void>
}

export class ConversationProtocolError extends Error {
  readonly status: number
  readonly code: string
  readonly retryable: boolean
  readonly details?: Record<string, unknown>

  constructor(
    status: number,
    code: string,
    message: string,
    options: { retryable?: boolean; details?: Record<string, unknown> } = {},
  ) {
    super(message)
    this.name = 'ConversationProtocolError'
    this.status = status
    this.code = code
    this.retryable = options.retryable ?? false
    this.details = options.details
  }
}

export function isConversationProtocolError(
  value: unknown,
): value is ConversationProtocolError {
  return value instanceof ConversationProtocolError
}

export interface ConversationItemView {
  itemId: string
  threadId: string
  kind: ConversationEventKind
  role: string
  content: string
  status: string
  timestamp: number
  seq?: number
  local: boolean
  sendStatus?: ConversationSendStatus
  detail?: string
  /** 历史、工具和审批记录一律只读。 */
  readOnly: true
  /** 展示回放不执行工具，也没有审批动作入口。 */
  executesTool: false
}

export interface ConversationThreadView {
  threadId: string
  title: string
  deleted: boolean
  cursor: number
  headSeq: number
  tombstone?: ConversationTombstone
  items: ConversationItemView[]
}

export interface DuplicateConflict {
  threadId: string
  sourceEventId: string
  existingContent: string
  incomingContent: string
  detectedAt: number
}

export interface ConversationClientState {
  deviceId: string
  workspaceId: string
  offline: boolean
  threads: ConversationThreadView[]
  tombstones: ConversationTombstone[]
  outbox: ConversationOutboxRecord[]
  deletions: ConversationDeletionRecord[]
  duplicateConflicts: DuplicateConflict[]
  syncOrder: string[]
  lastError?: { code: string; message: string }
}

export interface ConversationSyncResult {
  status: 'synced' | 'offline' | 'error'
  applied: number
  threads: number
  tombstones: number
  acks: number
  error?: { code: string; message: string }
}

export interface ComposeMessageResult {
  itemId: string
  status: ConversationSendStatus | 'persist-failed'
  bubbleVisible: boolean
  /** 持久化失败时必须留住输入。 */
  inputRetained: boolean
  detail: string
}

export interface BeginDeletionInput {
  sourceThreadId: string
  targetThreadId: string
  targetItemId: string
  summaryMarkdown: string
  deletionId?: string
}

export interface ConversationClientOptions {
  deviceId: string
  workspaceId: string
  transport: ConversationTransport
  adapter: ConversationAdapter
  store: ConversationOutboxStore
  now?: () => number
  idFactory?: () => string
}

interface StoredThread {
  thread: ConversationThread
  events: ConversationEvent[]
  cursor: number
  headSeq: number
  deleted: boolean
  tombstone?: ConversationTombstone
}

const encoder = new TextEncoder()

function defaultNow(): number {
  return Math.floor(Date.now() / 1000)
}

function defaultIdFactory(): string {
  if (typeof globalThis.crypto?.randomUUID === 'function') {
    return globalThis.crypto.randomUUID()
  }
  return `item-${Date.now()}-${Math.random().toString(16).slice(2)}`
}

function dedupeKey(event: Pick<ConversationEventInput, 'thread_id' | 'source_event_id'>): string {
  return `${event.thread_id}\u0000${event.source_event_id}`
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

function cloneEvent(event: ConversationEventInput): ConversationEventInput {
  return { ...event }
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

function titleFromContent(content: string): string {
  const firstLine = content.split(/\r?\n/, 1)[0]?.trim() ?? ''
  if (!firstLine) return '新会话'
  return firstLine.length > 24 ? `${firstLine.slice(0, 24)}…` : firstLine
}

/**
 * 设备侧会话客户端。
 *
 * 所有方法都是固定样例、界面演示和 Node 验收可复用的纯 TypeScript 逻辑；
 * 网络、SQLite 与 Codex 适配器通过构造参数注入。
 */
export class ConversationClient {
  readonly deviceId: string
  readonly workspaceId: string

  private readonly transport: ConversationTransport
  private readonly adapter: ConversationAdapter
  private readonly store: ConversationOutboxStore
  private readonly nowFn: () => number
  private readonly idFactory: () => string

  private readonly threads = new Map<string, StoredThread>()
  private readonly tombstones = new Map<string, ConversationTombstone>()
  private readonly outbox = new Map<string, ConversationOutboxRecord>()
  private readonly deletions = new Map<string, ConversationDeletionRecord>()
  private readonly seen = new Map<string, ConversationEvent>()
  private readonly localOrder = new Map<string, number>()
  private readonly inFlight = new Set<string>()
  private duplicateConflicts: DuplicateConflict[] = []
  private syncOrder: string[] = []
  private offlineValue = false
  private localSequence = 0
  private lastErrorValue: { code: string; message: string } | undefined

  constructor(options: ConversationClientOptions) {
    this.deviceId = options.deviceId
    this.workspaceId = options.workspaceId
    this.transport = options.transport
    this.adapter = options.adapter
    this.store = options.store
    this.nowFn = options.now ?? defaultNow
    this.idFactory = options.idFactory ?? defaultIdFactory
  }

  now(): number {
    return this.nowFn()
  }

  get offline(): boolean {
    return this.offlineValue
  }

  disconnect(): void {
    this.offlineValue = true
  }

  /**
   * 模拟进程重启：从持久化层恢复删除标记与 outbox。
   * 删除标记先于活动线程处理；调用中的发送恢复为 unknown，不自动重发。
   */
  async restore(): Promise<void> {
    const tombstones = await this.store.loadTombstones()
    for (const tombstone of tombstones) {
      this.tombstones.set(tombstone.thread_id, cloneTombstone(tombstone))
      if (!this.threads.has(tombstone.thread_id)) {
        const at = this.now()
        this.threads.set(tombstone.thread_id, {
          thread: {
            thread_id: tombstone.thread_id,
            title: tombstone.thread_id,
            created_at: at,
            updated_at: at,
          },
          events: [],
          cursor: 0,
          headSeq: 0,
          deleted: true,
          tombstone: cloneTombstone(tombstone),
        })
      }
    }
    const deletions = await this.store.loadDeletions()
    for (const deletion of deletions) {
      this.deletions.set(deletion.deletionId, cloneDeletion(deletion))
    }
    const records = await this.store.loadOutbox()
    for (const record of records) {
      const restored = cloneOutbox(record)
      if (this.tombstones.has(restored.threadId)) {
        await this.store.deleteOutbox(restored.itemId)
        continue
      }
      if (!this.threads.has(restored.threadId)) {
        this.ensureThread({
          thread_id: restored.threadId,
          title: titleFromContent(restored.event.content),
        })
      }
      this.localOrder.set(restored.itemId, ++this.localSequence)
      if (restored.status === 'dispatching') {
        restored.status = 'unknown'
        restored.delivery = 'unknown'
        restored.detail =
          '进程在调用来源适配器期间退出；保持结果未确认，先核对适配器回执，不自动重发'
        restored.updatedAt = this.now()
        await this.store.saveOutbox(restored)
      }
      this.outbox.set(restored.itemId, restored)
    }
  }

  /**
   * 重连同步：先应用删除标记，再恢复活动线程；随后尝试删除回执与待发气泡。
   */
  async reconnect(): Promise<ConversationSyncResult> {
    this.offlineValue = false
    const sync = await this.sync()
    if (sync.status === 'synced') await this.flushOutbox()
    else this.offlineValue = true
    return sync
  }

  async sync(): Promise<ConversationSyncResult> {
    if (this.offlineValue) {
      return { status: 'offline', applied: 0, threads: 0, tombstones: 0, acks: 0 }
    }
    this.syncOrder = []
    let applied = 0
    let tombstoneCount = 0
    let threadCount = 0
    try {
      const list = await this.transport.listConversations(this.workspaceId)
      // 协议要求：重连先处理删除标记，再恢复活动线程。
      for (const tombstone of list.tombstones) {
        if (await this.applyTombstone(tombstone)) tombstoneCount += 1
        this.syncOrder.push(`tombstone:${tombstone.thread_id}`)
      }
      for (const thread of list.conversations) {
        if (this.tombstones.has(thread.thread_id)) continue
        const stored = this.threads.get(thread.thread_id)
        if (stored?.deleted) continue
        const target = this.ensureThread(thread)
        applied += await this.pullThread(target)
        threadCount += 1
        this.syncOrder.push(`thread:${thread.thread_id}`)
      }
      const acks = await this.flushDeletionAcks()
      this.lastErrorValue = undefined
      return { status: 'synced', applied, threads: threadCount, tombstones: tombstoneCount, acks }
    } catch (error) {
      const protocolError = this.asError(error)
      this.lastErrorValue = { code: protocolError.code, message: protocolError.message }
      return {
        status: 'error',
        applied,
        threads: threadCount,
        tombstones: tombstoneCount,
        acks: 0,
        error: { code: protocolError.code, message: protocolError.message },
      }
    }
  }

  /**
   * 本机发消息：生成稳定 item_id 后立即显示气泡，持久化成功才调用适配器。
   */
  async composeMessage(threadId: string, text: string): Promise<ComposeMessageResult> {
    const content = text
    if (!content.trim()) throw new Error('消息不能为空')
    const stored = this.ensureThread({ thread_id: threadId, title: titleFromContent(content) })
    const itemId = this.idFactory()
    const event: ConversationEventInput = {
      workspace_id: this.workspaceId,
      thread_id: threadId,
      source_event_id: `${this.deviceId}:${threadId}:${itemId}`,
      turn_id: `${this.deviceId}:${threadId}:turn-local`,
      item_id: itemId,
      kind: 'message',
      role: 'user',
      content,
      status: 'completed',
      timestamp: this.now(),
    }
    const record: ConversationOutboxRecord = {
      itemId,
      threadId,
      event,
      status: 'pending',
      persisted: false,
      posted: false,
      delivery: 'queued',
      createdAt: this.now(),
      updatedAt: this.now(),
    }
    // 先放入内存镜像，保证气泡在持久化与派发之前立即出现。
    this.outbox.set(itemId, record)
    this.localOrder.set(itemId, ++this.localSequence)
    stored.thread.updated_at = this.now()

    try {
      await this.store.saveOutbox(record)
    } catch (error) {
      const message = String(error instanceof Error ? error.message : error)
      record.error = `persist_failed: ${message}`
      record.detail = '本机持久化失败；输入保留，未调用适配器'
      record.updatedAt = this.now()
      return {
        itemId,
        status: 'persist-failed',
        bubbleVisible: true,
        inputRetained: true,
        detail: record.detail,
      }
    }

    record.persisted = true
    await this.saveOutbox(record)
    if (this.offlineValue) {
      record.status = 'pending'
      record.delivery = 'not-sent'
      record.detail = '当前离线；已确认尚未投递，重连后按同一 item_id 只发送一次'
      record.updatedAt = this.now()
      await this.saveOutbox(record)
      return {
        itemId,
        status: 'pending',
        bubbleVisible: true,
        inputRetained: false,
        detail: record.detail,
      }
    }
    return this.dispatch(record)
  }

  /**
   * 仅对确认尚未投递的气泡重新发送；dispatching/unknown 不在此列。
   */
  async flushOutbox(): Promise<{ sent: number; confirmed: number; unknown: number }> {
    if (this.offlineValue) return { sent: 0, confirmed: 0, unknown: 0 }
    let sent = 0
    let confirmed = 0
    let unknown = 0
    for (const record of [...this.outbox.values()]) {
      if (this.tombstones.has(record.threadId)) {
        await this.dropOutbox(record.itemId)
        continue
      }
      if (!record.persisted) continue
      if (record.status === 'pending') {
        const result = await this.dispatch(record)
        sent += 1
        if (result.status === 'confirmed') confirmed += 1
        if (result.status === 'unknown') unknown += 1
      } else if (record.status === 'confirmed' && !record.posted) {
        await this.postConfirmed(record, record.event)
        if (record.posted) confirmed += 1
      }
    }
    return { sent, confirmed, unknown }
  }

  /**
   * 核对 unknown 气泡：先查来源适配器回执，再决定确认、回到待发或保持未确认。
   */
  async resolveUnknown(itemId: string): Promise<ConversationSendStatus> {
    const record = this.outbox.get(itemId)
    if (!record) throw new Error(`unknown outbox item ${itemId}`)
    if (record.status !== 'unknown') return record.status
    let receipt: ConversationAdapterReceipt | null
    try {
      receipt = await this.adapter.lookup(record.threadId, record.itemId)
    } catch (error) {
      record.detail = `核对适配器回执失败：${String(error)}`
      record.updatedAt = this.now()
      await this.saveOutbox(record)
      return record.status
    }
    if (!receipt || receipt.delivery === 'unknown') {
      record.detail = '来源适配器仍无法确认结果；保持未确认，不自动重发'
      record.updatedAt = this.now()
      await this.saveOutbox(record)
      return record.status
    }
    if (receipt.delivery === 'not-sent') {
      record.status = 'pending'
      record.delivery = 'not-sent'
      record.detail = '来源适配器确认尚未投递；回到待发，可在重连后重试'
      record.updatedAt = this.now()
      await this.saveOutbox(record)
      return record.status
    }
    record.status = 'confirmed'
    record.delivery = 'confirmed'
    record.detail = receipt.detail ?? '来源适配器回执确认已投递'
    record.updatedAt = this.now()
    await this.saveOutbox(record)
    await this.postConfirmed(record, receipt.event ?? record.event)
    return record.status
  }

  /**
   * 摘要转入并删除来源线程。顺序：保存摘要 -> 校验 -> 确认目标摘要 -> 请求删除
   * -> 登记墓碑 -> 清理本机投影与待传项 -> 回执。
   */
  async beginDeletion(input: BeginDeletionInput): Promise<ConversationDeletionRecord> {
    if (input.sourceThreadId === input.targetThreadId) {
      throw new ConversationProtocolError(
        400,
        'deletion_target_invalid',
        '目标线程与来源线程必须不同',
      )
    }
    if (!input.summaryMarkdown.trim()) {
      throw new ConversationProtocolError(400, 'summary_empty', '摘要 Markdown 不能为空')
    }
    const deletionId = input.deletionId ?? this.idFactory()
    const summarySha256 = await sha256Hex(input.summaryMarkdown)
    const existing = this.deletions.get(deletionId)
    if (existing) {
      if (
        existing.threadId !== input.sourceThreadId ||
        existing.targetThreadId !== input.targetThreadId ||
        existing.targetItemId !== input.targetItemId ||
        existing.summarySha256 !== summarySha256
      ) {
        throw new ConversationProtocolError(
          409,
          'deletion_id_conflict',
          '同一删除 ID 已绑定不同参数',
        )
      }
      return existing
    }

    const record: ConversationDeletionRecord = {
      deletionId,
      threadId: input.sourceThreadId,
      targetThreadId: input.targetThreadId,
      targetItemId: input.targetItemId,
      summaryMarkdown: input.summaryMarkdown,
      summarySha256,
      stage: 'summary-saved',
      ackState: 'pending',
      acks: [],
      createdAt: this.now(),
      updatedAt: this.now(),
    }
    this.deletions.set(deletionId, record)

    // 1. 先保存隔离 Markdown 摘要并校验哈希。
    try {
      record.summaryPath = await this.store.writeSummary(deletionId, input.summaryMarkdown)
      const verified = await this.store.verifySummary(deletionId, summarySha256)
      if (!verified) {
        throw new ConversationProtocolError(
          500,
          'summary_verify_failed',
          '保存后的摘要哈希与请求不一致',
        )
      }
    } catch (error) {
      record.error = this.asError(error).message
      record.updatedAt = this.now()
      await this.store.saveDeletion(record)
      throw error
    }
    record.stage = 'summary-verified'
    record.updatedAt = this.now()
    await this.store.saveDeletion(record)

    // 2. 确认目标线程已提交摘要事件，内容哈希一致。
    const targetConfirmed = await this.confirmTargetSummary(
      input.targetThreadId,
      input.targetItemId,
      summarySha256,
    )
    if (!targetConfirmed) {
      record.error = 'target_summary_unconfirmed'
      record.updatedAt = this.now()
      await this.store.saveDeletion(record)
      throw new ConversationProtocolError(
        409,
        'target_summary_unconfirmed',
        '目标线程尚未提交哈希一致的摘要事件',
      )
    }
    record.stage = 'target-confirmed'
    record.updatedAt = this.now()
    await this.store.saveDeletion(record)

    // 3. 请求服务端在同一事务登记删除标记。
    record.stage = 'deletion-requested'
    record.updatedAt = this.now()
    await this.store.saveDeletion(record)
    let receipt: ConversationDeletionReceipt
    try {
      receipt = await this.transport.requestDeletion(this.workspaceId, input.sourceThreadId, {
        workspace_id: this.workspaceId,
        deletion_id: deletionId,
        summary_sha256: summarySha256,
        target_thread_id: input.targetThreadId,
        target_item_id: input.targetItemId,
      })
    } catch (error) {
      record.error = this.asError(error).message
      record.updatedAt = this.now()
      await this.store.saveDeletion(record)
      throw error
    }
    record.serverSeq = receipt.seq
    record.stage = 'deletion-registered'
    record.updatedAt = this.now()
    await this.store.saveDeletion(record)

    await this.applyTombstone({
      thread_id: receipt.thread_id,
      deletion_id: receipt.deletion_id,
      seq: receipt.seq,
      summary_sha256: receipt.summary_sha256,
      target_thread_id: receipt.target_thread_id,
      target_item_id: receipt.target_item_id,
    })

    // 4. 本机持久化清理标记并清空投影/待传项后才回执。
    await this.cleanupDeletedThread(record)
    record.stage = 'local-cleaned'
    record.updatedAt = this.now()
    await this.store.saveDeletion(record)
    if (!this.offlineValue) await this.tryAckDeletion(record)
    return record
  }

  async queryDeletionProgress(
    deletionId: string,
  ): Promise<ConversationDeletionProgress | null> {
    const record = this.deletions.get(deletionId)
    if (!record) throw new Error(`unknown deletion ${deletionId}`)
    const progress = await this.transport.listDeletionProgress(
      this.workspaceId,
      record.threadId,
      deletionId,
    )
    const found = progress.find((entry) => entry.deletion_id === deletionId) ?? null
    if (found) {
      record.acks = found.devices.map((device) => ({ ...device }))
      record.updatedAt = this.now()
      await this.store.saveDeletion(record)
    }
    return found
  }

  async ackDeletion(deletionId: string): Promise<ConversationDeletionRecord> {
    const record = this.deletions.get(deletionId)
    if (!record) throw new Error(`unknown deletion ${deletionId}`)
    if (record.serverSeq === undefined) {
      throw new ConversationProtocolError(
        409,
        'deletion_not_registered',
        '删除标记尚未在服务端登记，不能回执',
      )
    }
    if (record.stage !== 'local-cleaned' && record.stage !== 'acknowledged') {
      await this.cleanupDeletedThread(record)
      record.stage = 'local-cleaned'
      record.updatedAt = this.now()
      await this.store.saveDeletion(record)
    }
    await this.tryAckDeletion(record)
    return record
  }

  threadView(threadId: string): ConversationThreadView | undefined {
    const stored = this.threads.get(threadId)
    if (!stored) return undefined
    const items: ConversationItemView[] = stored.events.map((event) => this.eventItem(event))
    const pending = [...this.outbox.values()]
      .filter((record) => record.threadId === threadId && !record.posted)
      .sort((a, b) => (this.localOrder.get(a.itemId) ?? 0) - (this.localOrder.get(b.itemId) ?? 0))
    for (const record of pending) {
      items.push(this.outboxItem(record))
    }
    return {
      threadId,
      title: stored.thread.title,
      deleted: stored.deleted,
      cursor: stored.cursor,
      headSeq: stored.headSeq,
      ...(stored.tombstone ? { tombstone: cloneTombstone(stored.tombstone) } : {}),
      items,
    }
  }

  /**
   * 只读历史视图：不含任何执行入口，回放不会调用适配器或工具。
   */
  renderReadOnlyHistory(threadId: string): ConversationItemView[] {
    return this.threadView(threadId)?.items ?? []
  }

  getOutboxRecord(itemId: string): ConversationOutboxRecord | undefined {
    const record = this.outbox.get(itemId)
    return record ? cloneOutbox(record) : undefined
  }

  getDeletion(deletionId: string): ConversationDeletionRecord | undefined {
    const record = this.deletions.get(deletionId)
    return record ? cloneDeletion(record) : undefined
  }

  getTombstones(): ConversationTombstone[] {
    return [...this.tombstones.values()].map(cloneTombstone)
  }

  getThreadEvents(threadId: string): ConversationEvent[] {
    return (this.threads.get(threadId)?.events ?? []).map((event) => ({ ...event }))
  }

  snapshot(): ConversationClientState {
    return {
      deviceId: this.deviceId,
      workspaceId: this.workspaceId,
      offline: this.offlineValue,
      threads: [...this.threads.keys()]
        .map((threadId) => this.threadView(threadId))
        .filter((view): view is ConversationThreadView => view !== undefined),
      tombstones: this.getTombstones(),
      outbox: [...this.outbox.values()].map(cloneOutbox),
      deletions: [...this.deletions.values()].map(cloneDeletion),
      duplicateConflicts: this.duplicateConflicts.map((entry) => ({ ...entry })),
      syncOrder: [...this.syncOrder],
      ...(this.lastErrorValue ? { lastError: { ...this.lastErrorValue } } : {}),
    }
  }

  private ensureThread(thread: {
    thread_id: string
    title?: string
    created_at?: number
    updated_at?: number
  }): StoredThread {
    let stored = this.threads.get(thread.thread_id)
    if (!stored) {
      const at = thread.updated_at ?? thread.created_at ?? this.now()
      stored = {
        thread: {
          thread_id: thread.thread_id,
          title: thread.title || thread.thread_id,
          created_at: thread.created_at ?? at,
          updated_at: thread.updated_at ?? at,
        },
        events: [],
        cursor: 0,
        headSeq: 0,
        deleted: this.tombstones.has(thread.thread_id),
        ...(this.tombstones.get(thread.thread_id)
          ? { tombstone: cloneTombstone(this.tombstones.get(thread.thread_id)!) }
          : {}),
      }
      this.threads.set(thread.thread_id, stored)
      return stored
    }
    if (!stored.deleted) {
      stored.thread = {
        ...stored.thread,
        title: thread.title || stored.thread.title,
        updated_at: Math.max(stored.thread.updated_at, thread.updated_at ?? stored.thread.updated_at),
      }
    }
    return stored
  }

  private async pullThread(stored: StoredThread): Promise<number> {
    let applied = 0
    for (let pageIndex = 0; pageIndex < 1000; pageIndex += 1) {
      if (stored.deleted || this.tombstones.has(stored.thread.thread_id)) {
        stored.events = []
        return applied
      }
      let page: ConversationEventsPage
      try {
        page = await this.transport.pullEvents(
          this.workspaceId,
          stored.thread.thread_id,
          stored.cursor,
          100,
        )
      } catch (error) {
        const protocolError = this.asError(error)
        if (protocolError.status === 410) {
          // 服务端返回 410：清除该线程投影，下一步核对删除标记。
          await this.clearProjection(stored.thread.thread_id)
          return applied
        }
        throw error
      }
      const events = [...page.events].sort((a, b) => a.seq - b.seq)
      for (const event of events) {
        if (event.seq <= stored.cursor) continue
        if (await this.applyEvent(stored, event)) applied += 1
      }
      stored.headSeq = Math.max(stored.headSeq, page.head_seq)
      if (!page.has_more || events.length === 0) break
      if (stored.cursor >= page.head_seq) break
    }
    return applied
  }

  private async applyEvent(stored: StoredThread, event: ConversationEvent): Promise<boolean> {
    if (stored.deleted || this.tombstones.has(event.thread_id)) return false
    const key = dedupeKey(event)
    const existing = this.seen.get(key)
    if (existing) {
      if (!sameEventContent(existing, event)) {
        this.duplicateConflicts.push({
          threadId: event.thread_id,
          sourceEventId: event.source_event_id,
          existingContent: existing.content,
          incomingContent: event.content,
          detectedAt: this.now(),
        })
      }
      return false
    }
    this.seen.set(key, { ...event })
    const outbox = this.outbox.get(event.item_id)
    if (outbox && outbox.threadId === event.thread_id) {
      this.outbox.delete(event.item_id)
      this.localOrder.delete(event.item_id)
      await this.store.deleteOutbox(event.item_id)
    }
    stored.events.push({ ...event })
    stored.events.sort((a, b) => a.seq - b.seq)
    stored.cursor = Math.max(stored.cursor, event.seq)
    stored.headSeq = Math.max(stored.headSeq, event.seq)
    if (event.kind === 'message' && stored.thread.title === stored.thread.thread_id) {
      stored.thread.title = titleFromContent(event.content)
    }
    stored.thread.updated_at = Math.max(stored.thread.updated_at, event.timestamp)
    return true
  }

  private async dispatch(record: ConversationOutboxRecord): Promise<ComposeMessageResult> {
    if (this.inFlight.has(record.itemId)) {
      return {
        itemId: record.itemId,
        status: record.status,
        bubbleVisible: true,
        inputRetained: false,
        detail: '发送已在进行中',
      }
    }
    this.inFlight.add(record.itemId)
    record.status = 'dispatching'
    record.updatedAt = this.now()
    await this.saveOutbox(record)
    let receipt: ConversationAdapterReceipt
    try {
      receipt = await this.adapter.send(cloneEvent(record.event))
    } catch (error) {
      // 调用可能已经发生但回执丢失，保守进入 unknown，不自动重发。
      receipt = { delivery: 'unknown', detail: `适配器调用异常：${String(error)}` }
    } finally {
      this.inFlight.delete(record.itemId)
    }

    if (receipt.delivery === 'confirmed') {
      record.status = 'confirmed'
      record.delivery = 'confirmed'
      record.detail = receipt.detail ?? '来源适配器已确认投递'
      record.updatedAt = this.now()
      await this.saveOutbox(record)
      await this.postConfirmed(record, receipt.event ?? record.event)
    } else if (receipt.delivery === 'not-sent') {
      record.status = 'pending'
      record.delivery = 'not-sent'
      record.detail = receipt.detail ?? '已确认尚未投递；重连后只发送一次'
      record.updatedAt = this.now()
      await this.saveOutbox(record)
    } else {
      record.status = 'unknown'
      record.delivery = 'unknown'
      record.detail =
        receipt.detail ?? '已调用来源适配器但回执丢失；保持结果未确认，不自动重发'
      record.updatedAt = this.now()
      await this.saveOutbox(record)
    }
    return {
      itemId: record.itemId,
      status: record.status,
      bubbleVisible: true,
      inputRetained: false,
      detail: record.detail ?? '',
    }
  }

  private async postConfirmed(
    record: ConversationOutboxRecord,
    event: ConversationEventInput,
  ): Promise<void> {
    try {
      const saved = await this.transport.postEvent(this.workspaceId, cloneEvent(event))
      record.posted = true
      record.updatedAt = this.now()
      const stored = this.threads.get(saved.thread_id)
      if (stored) await this.applyEvent(stored, saved)
      else {
        const target = this.ensureThread({
          thread_id: saved.thread_id,
          title: titleFromContent(saved.content),
          created_at: saved.timestamp,
          updated_at: saved.timestamp,
        })
        await this.applyEvent(target, saved)
      }
      if (this.outbox.get(record.itemId) === record) {
        this.outbox.delete(record.itemId)
        this.localOrder.delete(record.itemId)
        await this.store.deleteOutbox(record.itemId)
      }
    } catch (error) {
      const protocolError = this.asError(error)
      record.error = `${protocolError.code}: ${protocolError.message}`
      record.detail = '来源适配器已确认，但镜像写入失败；保留本地气泡并等待重试'
      record.updatedAt = this.now()
      await this.saveOutbox(record)
      if (protocolError.code === 'event_id_conflict') {
        this.duplicateConflicts.push({
          threadId: record.threadId,
          sourceEventId: record.event.source_event_id,
          existingContent: protocolError.message,
          incomingContent: record.event.content,
          detectedAt: this.now(),
        })
      }
    }
  }

  private async confirmTargetSummary(
    targetThreadId: string,
    targetItemId: string,
    summarySha256: string,
  ): Promise<ConversationEvent | undefined> {
    let stored = this.threads.get(targetThreadId)
    if (!stored) {
      stored = this.ensureThread({
        thread_id: targetThreadId,
        title: '目标线程',
        created_at: this.now(),
        updated_at: this.now(),
      })
      await this.pullThread(stored)
    }
    const local = stored.events.find(
      (event) => event.item_id === targetItemId && event.kind === 'message',
    )
    if (local && (await sha256Hex(local.content)) === summarySha256) return local
    // 本地尚无该摘要事件时，主动补拉目标线程。
    await this.pullThread(stored)
    const refreshed = stored.events.find(
      (event) => event.item_id === targetItemId && event.kind === 'message',
    )
    if (refreshed && (await sha256Hex(refreshed.content)) === summarySha256) return refreshed
    return undefined
  }

  private async applyTombstone(tombstone: ConversationTombstone): Promise<boolean> {
    if (this.tombstones.has(tombstone.thread_id)) return false
    this.tombstones.set(tombstone.thread_id, cloneTombstone(tombstone))
    const stored = this.threads.get(tombstone.thread_id)
    if (stored) {
      stored.deleted = true
      stored.events = []
      stored.tombstone = cloneTombstone(tombstone)
    }
    for (const record of [...this.outbox.values()]) {
      if (record.threadId === tombstone.thread_id) {
        await this.dropOutbox(record.itemId)
      }
    }
    if (!this.deletions.has(tombstone.deletion_id)) {
      // 离线设备从删除标记得知需要清理；先记本机清理完成，重连时再回执。
      const received: ConversationDeletionRecord = {
        deletionId: tombstone.deletion_id,
        threadId: tombstone.thread_id,
        targetThreadId: tombstone.target_thread_id,
        targetItemId: tombstone.target_item_id,
        summaryMarkdown: '',
        summarySha256: tombstone.summary_sha256,
        stage: 'local-cleaned',
        serverSeq: tombstone.seq,
        ackState: 'pending',
        acks: [],
        createdAt: this.now(),
        updatedAt: this.now(),
      }
      this.deletions.set(tombstone.deletion_id, received)
      await this.store.clearThread(tombstone.thread_id)
      await this.store.saveDeletion(received)
    }
    await this.store.saveTombstone(tombstone)
    return true
  }

  private async cleanupDeletedThread(record: ConversationDeletionRecord): Promise<void> {
    const stored = this.threads.get(record.threadId)
    if (stored) {
      stored.deleted = true
      stored.events = []
    }
    for (const outbox of [...this.outbox.values()]) {
      if (outbox.threadId === record.threadId) await this.dropOutbox(outbox.itemId)
    }
    await this.store.clearThread(record.threadId)
  }

  private async clearProjection(threadId: string): Promise<void> {
    const stored = this.threads.get(threadId)
    if (stored) {
      stored.deleted = true
      stored.events = []
    }
    for (const record of [...this.outbox.values()]) {
      if (record.threadId === threadId) await this.dropOutbox(record.itemId)
    }
    await this.store.clearThread(threadId)
  }

  private async flushDeletionAcks(): Promise<number> {
    let acks = 0
    for (const record of [...this.deletions.values()]) {
      if (record.ackState === 'acked') continue
      // 只在服务端已登记删除标记后回执；失败在请求删除之前的本地记录不得清理线程。
      if (record.serverSeq === undefined) continue
      if (record.stage !== 'local-cleaned' && record.stage !== 'acknowledged') {
        await this.cleanupDeletedThread(record)
        record.stage = 'local-cleaned'
        record.updatedAt = this.now()
        await this.store.saveDeletion(record)
      }
      const acked = await this.tryAckDeletion(record)
      if (acked) acks += 1
    }
    return acks
  }

  private async tryAckDeletion(record: ConversationDeletionRecord): Promise<boolean> {
    try {
      const ack = await this.transport.ackDeletion(
        this.workspaceId,
        record.threadId,
        record.deletionId,
      )
      record.ackState = 'acked'
      record.stage = 'acknowledged'
      record.acks = [
        ...record.acks.filter((entry) => entry.device_id !== ack.device_id),
        { device_id: ack.device_id, acked: ack.acked, acked_at: ack.acked_at },
      ]
      record.updatedAt = this.now()
      record.error = undefined
      await this.store.saveDeletion(record)
      return true
    } catch (error) {
      record.ackState = 'pending'
      record.error = this.asError(error).message
      record.updatedAt = this.now()
      await this.store.saveDeletion(record)
      return false
    }
  }

  private async dropOutbox(itemId: string): Promise<void> {
    this.outbox.delete(itemId)
    this.localOrder.delete(itemId)
    await this.store.deleteOutbox(itemId)
  }

  private async saveOutbox(record: ConversationOutboxRecord): Promise<void> {
    try {
      await this.store.saveOutbox(cloneOutbox(record))
    } catch (error) {
      record.error = `persist_update_failed: ${String(error)}`
    }
  }

  private eventItem(event: ConversationEvent): ConversationItemView {
    return {
      itemId: event.item_id,
      threadId: event.thread_id,
      kind: event.kind,
      role: event.role,
      content: event.content,
      status: event.status,
      timestamp: event.timestamp,
      seq: event.seq,
      local: event.source_event_id.startsWith(`${this.deviceId}:`),
      readOnly: true,
      executesTool: false,
    }
  }

  private outboxItem(record: ConversationOutboxRecord): ConversationItemView {
    return {
      itemId: record.itemId,
      threadId: record.threadId,
      kind: record.event.kind,
      role: record.event.role,
      content: record.event.content,
      status: record.event.status,
      timestamp: record.event.timestamp,
      local: true,
      sendStatus: record.status,
      ...(record.detail ? { detail: record.detail } : {}),
      readOnly: true,
      executesTool: false,
    }
  }

  private asError(error: unknown): ConversationProtocolError {
    if (error instanceof ConversationProtocolError) return error
    return new ConversationProtocolError(0, 'client_error', String(error))
  }
}

/** 供界面显示编码后的 UTF-8 字节数。 */
export function conversationContentSize(content: string): number {
  return encoder.encode(content).byteLength
}
