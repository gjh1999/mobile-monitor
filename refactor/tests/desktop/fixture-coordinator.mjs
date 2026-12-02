/**
 * 固定样例用的内存协调服务（测试替身）。
 *
 * 只实现 B0 协议中双端验收需要的语义：对象、操作回执、版本、事件、ACK、租约。
 * 它不是 B1 Go 服务的实现，也不作为服务端交付物。
 */

import {
  ProtocolError,
  requestDigest,
  sha256Hex,
} from '../../desktop/dist-lib/sync/index.js'

const encoder = new TextEncoder()

export class FixtureCoordinator {
  constructor(fixtures, options = {}) {
    this.fixtures = fixtures
    this.now = options.now ?? (() => Math.floor(Date.now() / 1000))
    this.workspaceId = fixtures.workspace.workspace_id
    this.branch = fixtures.workspace.branch
    this.stream = fixtures.initial.stream
    this.headSeq = fixtures.initial.head_seq
    this.versions = new Map()
    this.objects = new Map()
    this.events = []
    this.receipts = new Map()
    this.acks = new Map()
    this.activeLease = { ...fixtures.initial.lease }
    // 夹具中的 B=18 是换主示例；本用例从当前有效租约 A=17 起算下一次取得。
    this.maxFencingToken = fixtures.initial.lease.fencing_token

    const initialPath = fixtures.initial.path
    this.versions.set(initialPath.path, {
      version: initialPath.version,
      sha256: initialPath.sha256,
      deleted: false,
    })
    for (const tombstone of fixtures.initial.tombstones) {
      this.versions.set(tombstone.path, {
        version: tombstone.version,
        sha256: null,
        deleted: true,
      })
    }
    for (const content of Object.values(fixtures.contents)) {
      this.objects.set(content.sha256, encoder.encode(content.text))
    }
    this.acks.set('device_B', fixtures.initial.b_last_ack_seq)
    this.acks.set('device_A', 0)
  }

  transportFor(deviceId) {
    return {
      uploadObject: (workspaceId, sha256, bytes) =>
        this.uploadObject(deviceId, workspaceId, sha256, bytes),
      downloadObject: (workspaceId, sha256) =>
        this.downloadObject(deviceId, workspaceId, sha256),
      submitOperation: (workspaceId, request) =>
        this.submitOperation(deviceId, workspaceId, request),
      pullEvents: (workspaceId, stream, afterSeq) =>
        this.pullEvents(deviceId, workspaceId, stream, afterSeq),
      ack: (workspaceId, stream, seq) => this.ack(deviceId, workspaceId, stream, seq),
      getManifest: (workspaceId, snapshotId) =>
        this.getManifest(deviceId, workspaceId, snapshotId),
      getOperation: (workspaceId, operationId) =>
        this.getOperation(deviceId, workspaceId, operationId),
      acquireLease: (workspaceId, device, now) =>
        this.acquireLease(workspaceId, device, now),
      renewLease: (workspaceId, lease, now) =>
        this.renewLease(workspaceId, lease, now),
      releaseLease: (workspaceId, lease) => this.releaseLease(workspaceId, lease),
    }
  }

  assertWorkspace(workspaceId) {
    if (workspaceId !== this.workspaceId) {
      throw new ProtocolError(403, 'forbidden', `unknown workspace ${workspaceId}`)
    }
  }

  async uploadObject(deviceId, workspaceId, sha256, bytes) {
    this.assertWorkspace(workspaceId)
    const actual = await sha256Hex(bytes)
    if (actual !== sha256) {
      throw new ProtocolError(
        400,
        'object_hash_mismatch',
        `uploaded bytes hash ${actual} do not match path hash ${sha256}`,
      )
    }
    const status = this.objects.has(sha256) ? 'existing' : 'created'
    if (!this.objects.has(sha256)) this.objects.set(sha256, new Uint8Array(bytes))
    return { sha256, size: bytes.byteLength, status, durable: true }
  }

  async downloadObject(deviceId, workspaceId, sha256) {
    this.assertWorkspace(workspaceId)
    const bytes = this.objects.get(sha256)
    if (!bytes) {
      throw new ProtocolError(404, 'object_not_found', `object ${sha256} not found`)
    }
    return new Uint8Array(bytes)
  }

  async submitOperation(deviceId, workspaceId, request) {
    this.assertWorkspace(workspaceId)
    const operation = request.operation
    const digest = await requestDigest({
      workspace_id: this.workspaceId,
      device_id: deviceId,
      branch: request.branch,
      operation_id: request.operation_id,
      operation,
    })

    const existing = this.receipts.get(request.operation_id)
    if (existing) {
      if (existing.request_digest !== digest) {
        throw new ProtocolError(
          409,
          'operation_id_conflict',
          `operation ${request.operation_id} already bound to another request`,
        )
      }
      return { ...existing.receipt, replayed: true }
    }

    if (request.branch !== this.branch) {
      throw new ProtocolError(409, 'branch_mismatch', `branch ${request.branch} is not registered`)
    }

    const lease = this.activeLease
    if (!request.lease) {
      throw new ProtocolError(403, 'lease_required', 'new write requires a lease')
    }
    if (!lease || request.lease.fencing_token !== lease.fencing_token) {
      throw new ProtocolError(
        403,
        'lease_fenced',
        `fencing token ${request.lease.fencing_token} is no longer current`,
      )
    }
    if (lease.expires_at <= this.now()) {
      throw new ProtocolError(403, 'lease_expired', 'lease has expired')
    }

    const current = this.versions.get(operation.path) ?? {
      version: 0,
      sha256: null,
      deleted: false,
    }
    if (operation.base_version !== current.version) {
      throw new ProtocolError(
        409,
        'base_version_mismatch',
        `base_version ${operation.base_version} does not match current version ${current.version}`,
      )
    }
    if (
      (operation.type === 'file.created' ||
        operation.type === 'file.updated' ||
        operation.type === 'file.renamed') &&
      !this.objects.has(operation.sha256)
    ) {
      throw new ProtocolError(409, 'object_missing', 'referenced object is not durable yet')
    }

    const resultVersion = current.version + 1
    this.headSeq += 1
    const seq = this.headSeq
    const deleted = operation.type === 'file.deleted'
    const sha256 = deleted ? null : operation.sha256
    this.versions.set(operation.path, {
      version: resultVersion,
      sha256,
      deleted,
    })
    const event = {
      event_id: `evt_W_files_${seq}`,
      workspace_id: this.workspaceId,
      stream: this.stream,
      seq,
      device_id: deviceId,
      event_type: operation.type,
      path: operation.path,
      base_version: operation.base_version,
      new_version: resultVersion,
      sha256,
      size: deleted ? 0 : operation.size,
      timestamp: this.now(),
    }
    this.events.push(event)
    const receipt = {
      operation_id: request.operation_id,
      replayed: false,
      request_digest: digest,
      event_id: event.event_id,
      stream: this.stream,
      seq,
      result_version: resultVersion,
      path: operation.path,
      sha256,
      size: event.size,
      committed_at: this.now(),
    }
    this.receipts.set(request.operation_id, { digest, receipt })
    return receipt
  }

  async pullEvents(deviceId, workspaceId, stream, afterSeq) {
    this.assertWorkspace(workspaceId)
    if (stream !== this.stream) {
      throw new ProtocolError(400, 'bad_request', `unknown stream ${stream}`)
    }
    const events = this.events
      .filter((event) => event.seq > afterSeq)
      .map((event) => ({ ...event }))
    return { workspace_id: this.workspaceId, stream: this.stream, events, head_seq: this.headSeq }
  }

  async ack(deviceId, workspaceId, stream, seq) {
    this.assertWorkspace(workspaceId)
    if (stream !== this.stream) {
      throw new ProtocolError(400, 'bad_request', `unknown stream ${stream}`)
    }
    const previous = this.acks.get(deviceId) ?? 0
    if (seq < previous) {
      throw new ProtocolError(409, 'ack_regression', `ack ${seq} < stored ${previous}`)
    }
    if (seq > this.headSeq) {
      throw new ProtocolError(409, 'ack_ahead', `ack ${seq} > head ${this.headSeq}`)
    }
    this.acks.set(deviceId, seq)
    return {
      previous_ack_seq: previous,
      ack_seq: seq,
      advanced: seq > previous,
      head_seq: this.headSeq,
    }
  }

  async getManifest(deviceId, workspaceId) {
    this.assertWorkspace(workspaceId)
    return {
      snapshot_id: this.fixtures.snapshot.snapshot_id,
      snapshot_seq: this.fixtures.snapshot.snapshot_seq,
      retention_until: this.fixtures.snapshot.retention_until,
      head_seq: this.headSeq,
      entries: this.fixtures.snapshot.entries.map((entry) => ({
        path: entry.path,
        version: entry.version,
        sha256: entry.sha256,
        size: entry.size,
        deleted: entry.deleted,
      })),
      next_cursor: null,
    }
  }

  async getOperation(deviceId, workspaceId, operationId) {
    this.assertWorkspace(workspaceId)
    const existing = this.receipts.get(operationId)
    if (!existing) {
      throw new ProtocolError(404, 'receipt_not_found', `operation ${operationId} has no receipt`)
    }
    return { ...existing.receipt, replayed: true }
  }

  async acquireLease(workspaceId, deviceId, now) {
    this.assertWorkspace(workspaceId)
    if (
      this.activeLease &&
      this.activeLease.device_id !== deviceId &&
      this.activeLease.expires_at > now
    ) {
      throw new ProtocolError(409, 'lease_held', 'another device holds an active lease')
    }
    this.maxFencingToken += 1
    this.activeLease = {
      lease_id: `lease-${deviceId.replace('device_', '')}-${this.maxFencingToken}`,
      device_id: deviceId,
      fencing_token: this.maxFencingToken,
      expires_at: now + 30,
    }
    return { ...this.activeLease }
  }

  async renewLease(workspaceId, lease, now) {
    this.assertWorkspace(workspaceId)
    if (
      !this.activeLease ||
      this.activeLease.lease_id !== lease.lease_id ||
      this.activeLease.fencing_token !== lease.fencing_token
    ) {
      throw new ProtocolError(403, 'lease_fenced', 'lease is not current')
    }
    this.activeLease.expires_at = now + 30
    return { ...this.activeLease }
  }

  async releaseLease(workspaceId, lease) {
    this.assertWorkspace(workspaceId)
    if (
      this.activeLease &&
      this.activeLease.lease_id === lease.lease_id &&
      this.activeLease.fencing_token === lease.fencing_token
    ) {
      this.activeLease = null
    }
  }

  eventCount() {
    return this.events.length
  }

  versionOf(path) {
    return this.versions.get(path)
  }

  ackOf(deviceId) {
    return this.acks.get(deviceId)
  }
}
