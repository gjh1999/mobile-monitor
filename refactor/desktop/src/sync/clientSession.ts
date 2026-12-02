/**
 * 双端验收使用的客户端会话模型。
 *
 * 负责本机文件、应用基线、游标、待传队列和冲突，按 B0 协议与 SyncTransport 交互。
 * 它用于固定样例与参数化双端验收；不是 A1 Rust 客户端核心的替代实现。
 */

import {
  conflictCopyPath,
  resolveConflict as resolveConflictRecord,
  type ResolveConflictResult,
} from './conflict.js'
import { requestDigest, sha256Hex, toCanonicalOperation } from './digest.js'
import { deriveProjectPhase } from './projectState.js'
import { ProtocolError, type FileEvent, type LeaseRecord, type OperationRequest, type OperationReceipt } from './protocol.js'
import { decideSchedule, type ScheduleDecision } from './scheduler.js'
import type { SyncTransport } from './transport.js'
import type {
  AppliedVersion,
  ConflictAction,
  ConflictRecord,
  ConflictSide,
  ContentRef,
  PendingOperation,
  SyncPhase,
  SyncPolicy,
  WaitReason,
} from './types.js'

const encoder = new TextEncoder()
const decoder = new TextDecoder()

export interface LocalFile {
  bytes: Uint8Array
  sha256: string
  text?: string
}

export interface ClientSessionOptions {
  deviceId: string
  workspaceId: string
  branch: string
  transport: SyncTransport
  policy?: SyncPolicy
  now?: () => number
  operationPrefix?: string
}

export interface SessionInit {
  cursor: number
  headSeq: number
  files: Record<
    string,
    { text?: string; bytes?: Uint8Array; sha256?: string; deleted?: boolean }
  >
  applied?: Record<string, AppliedVersion>
  policy?: SyncPolicy
  lastSuccessAt?: number | null
  enteredAt?: number | null
  lease?: LeaseRecord | null
}

export interface SaveResult {
  sha256: string
  operationId?: string
  flushed: boolean
  phase: SyncPhase
}

export interface FlushResult {
  status: 'flushed' | 'offline' | 'lease-required' | 'waiting' | 'error'
  submitted: OperationReceipt[]
  decision?: ScheduleDecision
  error?: ProtocolError
}

export interface PullResult {
  status: 'applied' | 'offline' | 'history-expired'
  applied: number
  conflicts: number
  error?: ProtocolError
}

export interface SessionState {
  deviceId: string
  workspaceId: string
  branch: string
  phase: SyncPhase
  waitReason?: WaitReason
  schedule: ScheduleDecision
  cursor: number
  headSeq: number
  pending: PendingOperation[]
  conflicts: ConflictRecord[]
  files: Record<string, { sha256: string; size: number } | null>
  applied: Record<string, AppliedVersion>
  lease: LeaseRecord | null
  leaseValid: boolean
  offline: boolean
  conflictCount: number
  ackAllowed: boolean
  lastError?: { code: string; message: string }
}

function makeContentRef(file: LocalFile): ContentRef {
  return {
    sha256: file.sha256,
    size: file.bytes.byteLength,
    ...(file.text !== undefined ? { text: file.text } : {}),
  }
}

export class ClientSession {
  readonly deviceId: string
  readonly workspaceId: string
  readonly branch: string

  private readonly transport: SyncTransport
  private readonly nowFn: () => number
  private readonly operationPrefix: string
  private readonly files = new Map<string, LocalFile>()
  private readonly applied = new Map<string, AppliedVersion>()
  private readonly pending = new Map<string, PendingOperation>()
  private readonly submittedOperations = new Set<string>()
  private readonly requestDigests = new Map<string, string>()
  private conflictsList: ConflictRecord[] = []
  private leaseRecord: LeaseRecord | null = null
  private cursorValue: number
  private headSeqValue: number
  private policyValue: SyncPolicy
  private lastSuccessValue: number | null = null
  private enteredAtValue: number | null = null
  private manualRequestedAtValue: number | null = null
  private offlineValue = false
  private syncingValue = false
  private branchBlockedValue: string | null = null
  private lastErrorValue: { code: string; message: string } | undefined
  private counter = 0

  constructor(options: ClientSessionOptions) {
    this.deviceId = options.deviceId
    this.workspaceId = options.workspaceId
    this.branch = options.branch
    this.transport = options.transport
    this.nowFn = options.now ?? (() => Math.floor(Date.now() / 1000))
    this.operationPrefix = options.operationPrefix ?? options.deviceId
    this.policyValue = options.policy ?? 'high'
    this.cursorValue = 0
    this.headSeqValue = 0
  }

  async initialize(init: SessionInit): Promise<void> {
    this.cursorValue = init.cursor
    this.headSeqValue = init.headSeq
    if (init.policy) this.policyValue = init.policy
    this.lastSuccessValue = init.lastSuccessAt ?? null
    this.enteredAtValue = init.enteredAt ?? null
    if (init.lease) this.leaseRecord = { ...init.lease }
    for (const [path, file] of Object.entries(init.files)) {
      if (file.deleted) continue
      const bytes = file.bytes ?? encoder.encode(file.text ?? '')
      const sha256 = file.sha256 ?? (await sha256Hex(bytes))
      this.files.set(path, {
        bytes,
        sha256,
        ...(file.text !== undefined ? { text: file.text } : {}),
      })
      this.applied.set(path, { version: 0, sha256, deleted: false })
    }
    if (init.applied) {
      for (const [path, applied] of Object.entries(init.applied)) {
        this.applied.set(path, { ...applied })
      }
    }
  }

  now(): number {
    return this.nowFn()
  }

  get policy(): SyncPolicy {
    return this.policyValue
  }

  get cursor(): number {
    return this.cursorValue
  }

  get headSeq(): number {
    return this.headSeqValue
  }

  get offline(): boolean {
    return this.offlineValue
  }

  get conflicts(): ConflictRecord[] {
    return this.conflictsList
  }

  getOperationDigest(operationId: string): string | undefined {
    return this.requestDigests.get(operationId)
  }

  setPolicy(policy: SyncPolicy): void {
    this.policyValue = policy
  }

  setLastSuccessAt(value: number | null): void {
    this.lastSuccessValue = value
  }

  enterProject(at = this.now()): void {
    this.enteredAtValue = at
  }

  setBranchBlocked(reason: string | null): void {
    this.branchBlockedValue = reason
  }

  scheduleDecision(manual = this.manualRequestedAtValue): ScheduleDecision {
    return decideSchedule({
      policy: this.policyValue,
      now: this.now(),
      hasPending: this.pending.size > 0,
      online: !this.offlineValue,
      lastSuccessAt: this.lastSuccessValue,
      enteredAt: this.enteredAtValue,
      manualRequestedAt: manual,
      branchBlocked: this.branchBlockedValue,
    })
  }

  requestManualMerge(): void {
    this.manualRequestedAtValue = this.now()
  }

  disconnect(): void {
    this.offlineValue = true
  }

  async reconnect(options: { pull?: boolean } = {}): Promise<PullResult | null> {
    this.offlineValue = false
    if (options.pull === false) return null
    return this.pullAndApply()
  }

  getLocalFile(path: string): LocalFile | undefined {
    return this.files.get(path)
  }

  listFiles(): Record<string, { sha256: string; size: number }> {
    const result: Record<string, { sha256: string; size: number }> = {}
    for (const [path, file] of this.files) {
      result[path] = { sha256: file.sha256, size: file.bytes.byteLength }
    }
    return result
  }

  getApplied(path: string): AppliedVersion | undefined {
    return this.applied.get(path)
  }

  async saveFile(path: string, content: string | Uint8Array): Promise<SaveResult> {
    const bytes = typeof content === 'string' ? encoder.encode(content) : content
    const sha256 = await sha256Hex(bytes)
    this.files.set(path, {
      bytes,
      sha256,
      ...(typeof content === 'string' ? { text: content } : {}),
    })

    const applied = this.applied.get(path)
    if (applied && !applied.deleted && applied.sha256 === sha256) {
      // 内容与已应用基线相同，撤销同路径待传项。
      this.pending.delete(path)
      return { sha256, flushed: false, phase: this.snapshot().phase }
    }

    const existing = this.pending.get(path)
    const baseVersion = applied?.version ?? 0
    const operation: PendingOperation = {
      operationId:
        existing && !this.submittedOperations.has(existing.operationId)
          ? existing.operationId
          : this.nextOperationId(),
      deviceId: this.deviceId,
      branch: this.branch,
      type: applied && applied.deleted ? 'file.created' : applied ? 'file.updated' : 'file.created',
      path,
      baseVersion,
      sha256,
      size: bytes.byteLength,
      queuedAt: this.now(),
      autoUpload: true,
      note: '本机已保存，等待调度',
    }
    this.pending.set(path, operation)

    if (this.policyValue === 'high' && !this.offlineValue && this.hasValidLease()) {
      const flush = await this.flushPending()
      return {
        sha256,
        operationId: operation.operationId,
        flushed: flush.status === 'flushed',
        phase: this.snapshot().phase,
      }
    }
    return {
      sha256,
      operationId: operation.operationId,
      flushed: false,
      phase: this.snapshot().phase,
    }
  }

  hasValidLease(): boolean {
    if (!this.leaseRecord) return false
    return this.leaseRecord.expires_at > this.now()
  }

  async acquireLease(): Promise<LeaseRecord> {
    if (!this.transport.acquireLease) {
      throw new Error('transport does not support lease acquisition')
    }
    const lease = await this.transport.acquireLease(
      this.workspaceId,
      this.deviceId,
      this.now(),
    )
    this.leaseRecord = { ...lease }
    return lease
  }

  async releaseLease(): Promise<void> {
    if (!this.leaseRecord || !this.transport.releaseLease) return
    await this.transport.releaseLease(this.workspaceId, this.leaseRecord)
    this.leaseRecord = null
  }

  private nextOperationId(): string {
    this.counter += 1
    return `${this.operationPrefix}-local-${this.counter}`
  }

  async flushPending(force = false): Promise<FlushResult> {
    if (this.offlineValue) return { status: 'offline', submitted: [] }
    if (!this.hasValidLease()) return { status: 'lease-required', submitted: [] }
    const decision = this.scheduleDecision()
    if (!force && !decision.immediate) {
      return { status: 'waiting', submitted: [], decision }
    }
    this.syncingValue = true
    const submitted: OperationReceipt[] = []
    try {
      for (const operation of this.pending.values()) {
        if (operation.autoUpload === false) continue
        if (operation.sha256) {
          const file = this.files.get(operation.path)
          if (!file || file.sha256 !== operation.sha256) {
            throw new Error(`pending content for ${operation.path} is missing`)
          }
          await this.transport.uploadObject(this.workspaceId, operation.sha256, file.bytes)
        }
        const request: OperationRequest = {
          operation_id: operation.operationId,
          branch: this.branch,
          operation: toCanonicalOperation(operation) as OperationRequest['operation'],
          lease: {
            lease_id: this.leaseRecord!.lease_id,
            fencing_token: this.leaseRecord!.fencing_token,
          },
        }
        // 在提交前先按协议计算摘要，便于证据核对与服务端回执比对。
        const digest = await requestDigest({
          workspace_id: this.workspaceId,
          device_id: this.deviceId,
          branch: this.branch,
          operation_id: operation.operationId,
          operation: toCanonicalOperation(operation),
        })
        this.requestDigests.set(operation.operationId, digest)
        const receipt = await this.transport.submitOperation(this.workspaceId, request)
        this.submittedOperations.add(operation.operationId)
        this.pending.delete(operation.path)
        this.applied.set(operation.path, {
          version: receipt.result_version,
          sha256: operation.sha256 ?? null,
          deleted: operation.type === 'file.deleted',
        })
        if (operation.type === 'file.deleted') this.files.delete(operation.path)
        this.cursorValue = Math.max(this.cursorValue, receipt.seq)
        this.headSeqValue = Math.max(this.headSeqValue, receipt.seq)
        this.lastSuccessValue = this.now()
        submitted.push(receipt)
        await this.safeAck(receipt.seq)
      }
      this.manualRequestedAtValue = null
      this.lastErrorValue = undefined
      return { status: 'flushed', submitted, decision }
    } catch (error) {
      const protocolError =
        error instanceof ProtocolError
          ? error
          : new ProtocolError(0, 'client_error', String(error))
      this.lastErrorValue = { code: protocolError.code, message: protocolError.message }
      if (
        protocolError.code === 'lease_fenced' ||
        protocolError.code === 'lease_expired' ||
        protocolError.code === 'lease_required'
      ) {
        this.leaseRecord = null
      }
      return { status: 'error', submitted, decision, error: protocolError }
    } finally {
      this.syncingValue = false
    }
  }

  async pullAndApply(): Promise<PullResult> {
    if (this.offlineValue) return { status: 'offline', applied: 0, conflicts: 0 }
    let events: FileEvent[]
    let headSeq: number
    try {
      const result = await this.transport.pullEvents(
        this.workspaceId,
        'files',
        this.cursorValue,
      )
      events = result.events
      headSeq = result.head_seq
    } catch (error) {
      const protocolError =
        error instanceof ProtocolError
          ? error
          : new ProtocolError(0, 'client_error', String(error))
      this.lastErrorValue = { code: protocolError.code, message: protocolError.message }
      return {
        status: protocolError.code === 'history_expired' ? 'history-expired' : 'offline',
        applied: 0,
        conflicts: 0,
        error: protocolError,
      }
    }

    this.syncingValue = true
    let applied = 0
    let conflicts = 0
    try {
      for (const event of events.sort((a, b) => a.seq - b.seq)) {
        if (event.seq <= this.cursorValue) continue
        const created = await this.applyEvent(event)
        if (created) conflicts += 1
        applied += 1
      }
      this.headSeqValue = Math.max(this.headSeqValue, headSeq)
      return { status: 'applied', applied, conflicts }
    } finally {
      this.syncingValue = false
    }
  }

  /**
   * 返回 true 表示本事件产生了新冲突。
   */
  private async applyEvent(event: FileEvent): Promise<boolean> {
    const applied = this.applied.get(event.path)
    const local = this.files.get(event.path)
    const baselineSha = applied && !applied.deleted ? applied.sha256 : null
    const localSha = local?.sha256 ?? null
    const eventSha = event.event_type === 'file.deleted' ? null : event.sha256
    const dirty = localSha !== baselineSha && localSha !== eventSha

    if (event.event_type === 'file.deleted') {
      let createdConflict = false
      if (dirty) {
        this.recordConflict(event, local, null, applied?.version ?? 0)
        createdConflict = true
      }
      this.files.delete(event.path)
      this.applied.set(event.path, {
        version: event.new_version,
        sha256: null,
        deleted: true,
      })
      this.cursorValue = event.seq
      await this.safeAck(event.seq)
      return createdConflict
    }

    if (event.sha256 === null) {
      throw new ProtocolError(500, 'protocol_violation', 'file event without content hash')
    }

    if (localSha === event.sha256) {
      this.applied.set(event.path, {
        version: event.new_version,
        sha256: event.sha256,
        deleted: false,
      })
      this.cursorValue = event.seq
      await this.safeAck(event.seq)
      return false
    }

    const remoteBytes = await this.downloadObject(event.sha256)
    const remoteSha = await sha256Hex(remoteBytes)
    if (remoteSha !== event.sha256) {
      throw new ProtocolError(500, 'object_hash_mismatch', 'downloaded object hash mismatch')
    }
    let createdConflict = false
    if (dirty) {
      this.recordConflict(event, local, {
        sha256: event.sha256,
        size: remoteBytes.byteLength,
        text: decoder.decode(remoteBytes),
        bytes: remoteBytes,
      }, applied?.version ?? 0)
      createdConflict = true
    }
    this.files.set(event.path, {
      bytes: remoteBytes,
      sha256: remoteSha,
      text: decoder.decode(remoteBytes),
    })
    this.applied.set(event.path, {
      version: event.new_version,
      sha256: event.sha256,
      deleted: false,
    })
    this.cursorValue = event.seq
    await this.safeAck(event.seq)
    return createdConflict
  }

  private async downloadObject(sha256: string): Promise<Uint8Array> {
    return this.transport.downloadObject(this.workspaceId, sha256)
  }

  private recordConflict(
    event: FileEvent,
    local: LocalFile | undefined,
    remote: ContentRef | null,
    localBaseVersion: number,
  ): void {
    const remoteSide: ConflictSide = remote
      ? {
          source: 'remote',
          deleted: false,
          sha256: remote.sha256,
          size: remote.size,
          text: remote.text,
          bytes: remote.bytes,
          version: event.new_version,
          deviceId: event.device_id,
        }
      : {
          source: 'remote',
          deleted: true,
          sha256: null,
          size: 0,
          version: event.new_version,
          deviceId: event.device_id,
        }
    const localSide: ConflictSide = local
      ? {
          source: 'local',
          deleted: false,
          sha256: local.sha256,
          size: local.bytes.byteLength,
          text: local.text,
          bytes: local.bytes,
          version: localBaseVersion,
          deviceId: this.deviceId,
        }
      : {
          source: 'local',
          deleted: true,
          sha256: null,
          size: 0,
          version: localBaseVersion,
          deviceId: this.deviceId,
        }
    const record: ConflictRecord = {
      conflictId: `${this.workspaceId}:${event.path}:${event.event_id}`,
      workspaceId: this.workspaceId,
      branch: this.branch,
      path: event.path,
      copyPath: conflictCopyPath(event.path, this.deviceId),
      local: localSide,
      remote: remoteSide,
      localBaseVersion,
      remoteVersion: event.new_version,
      eventId: event.event_id,
      detectedAt: this.now(),
      status: 'open',
    }
    this.conflictsList = [...this.conflictsList, record]
  }

  async resolveConflict(
    conflictId: string,
    action: ConflictAction,
    options: { mergedText?: string } = {},
  ): Promise<ResolveConflictResult> {
    const conflict = this.conflictsList.find((entry) => entry.conflictId === conflictId)
    if (!conflict) throw new Error(`unknown conflict ${conflictId}`)
    const result = await resolveConflictRecord(conflict, action, {
      now: this.now(),
      ...(options.mergedText !== undefined ? { mergedText: options.mergedText } : {}),
    })
    this.conflictsList = this.conflictsList.map((entry) =>
      entry.conflictId === conflictId ? result.conflict : entry,
    )
    this.pending.delete(conflict.path)
    if (result.localContent) {
      const bytes = result.localContent.bytes ?? encoder.encode(result.localContent.text ?? '')
      this.files.set(conflict.path, {
        bytes,
        sha256: result.localContent.sha256 ?? (await sha256Hex(bytes)),
        text: result.localContent.text ?? decoder.decode(bytes),
      })
    } else {
      this.files.delete(conflict.path)
    }
    if (result.operation) {
      const operation: PendingOperation = {
        ...result.operation,
        deviceId: this.deviceId,
        branch: this.branch,
      }
      this.pending.set(conflict.path, operation)
      if (this.policyValue === 'high' && !this.offlineValue && this.hasValidLease()) {
        await this.flushPending()
      }
    }
    return result
  }

  private async safeAck(seq: number): Promise<void> {
    try {
      await this.transport.ack(this.workspaceId, 'files', seq)
    } catch (error) {
      this.lastErrorValue = {
        code: error instanceof ProtocolError ? error.code : 'ack_failed',
        message: String(error),
      }
    }
  }

  private waitReasonFor(decision: ScheduleDecision): WaitReason | undefined {
    if (this.pending.size > 0 && !this.hasValidLease()) return 'lease'
    if (decision.reason === 'schedule') return 'schedule'
    if (decision.reason === 'entry') return 'entry'
    if (decision.reason === 'manual') return 'manual'
    if (decision.reason === 'offline') return 'reconnect'
    return undefined
  }

  snapshot(): SessionState {
    const decision = this.scheduleDecision()
    const waitReason = this.waitReasonFor(decision)
    const waiting =
      this.pending.size > 0 &&
      !this.offlineValue &&
      (waitReason !== undefined || !decision.immediate)
    const phaseDecision = deriveProjectPhase({
      online: !this.offlineValue,
      pausedReason: this.branchBlockedValue,
      writeFailure: null,
      conflicts: this.conflictsList,
      recovery: null,
      syncing: this.syncingValue,
      waiting,
      waitReason,
      pendingCount: this.pending.size,
      cursor: this.cursorValue,
      headSeq: this.headSeqValue,
    })
    const files: SessionState['files'] = {}
    for (const [path, file] of this.files) {
      files[path] = { sha256: file.sha256, size: file.bytes.byteLength }
    }
    const applied: Record<string, AppliedVersion> = {}
    for (const [path, version] of this.applied) applied[path] = { ...version }
    return {
      deviceId: this.deviceId,
      workspaceId: this.workspaceId,
      branch: this.branch,
      phase: phaseDecision.phase,
      ...(waitReason ? { waitReason } : {}),
      schedule: decision,
      cursor: this.cursorValue,
      headSeq: this.headSeqValue,
      pending: Array.from(this.pending.values()).map((entry) => ({ ...entry })),
      conflicts: this.conflictsList.map((entry) => ({ ...entry })),
      files,
      applied,
      lease: this.leaseRecord ? { ...this.leaseRecord } : null,
      leaseValid: this.hasValidLease(),
      offline: this.offlineValue,
      conflictCount: this.conflictsList.filter((entry) => entry.status === 'open').length,
      ackAllowed: phaseDecision.ackAllowed,
      ...(this.lastErrorValue ? { lastError: { ...this.lastErrorValue } } : {}),
    }
  }
}

