/**
 * 按 B0 协议访问 B1 协调服务的 HTTP 传输。
 *
 * 尚未与 B1 实例联调；固定样例验收不依赖此类。
 */

import {
  ProtocolError,
  type AckResult,
  type ErrorEnvelope,
  type LeaseRecord,
  type ManifestResponse,
  type OperationReceipt,
  type OperationRequest,
  type PullEventsResult,
  type UploadObjectResult,
} from './protocol.js'
import type { SyncTransport } from './transport.js'
import {
  ConversationProtocolError,
  type ConversationDeletionAck,
  type ConversationEvent,
  type ConversationTombstone,
  type ConversationTransport,
} from './conversation.js'

export interface HttpTransportOptions {
  baseUrl: string
  token: string
  fetchImpl?: typeof fetch
  timeoutMs?: number
}

function trimBaseUrl(baseUrl: string): string {
  return baseUrl.replace(/\/+$/, '')
}

async function parseError(response: Response): Promise<ProtocolError> {
  let envelope: ErrorEnvelope | undefined
  try {
    envelope = (await response.json()) as ErrorEnvelope
  } catch {
    envelope = undefined
  }
  const error = envelope?.error
  return new ProtocolError(
    response.status,
    error?.code ?? `http_${response.status}`,
    error?.message ?? `HTTP ${response.status}`,
    {
      retryable: error?.retryable ?? false,
      workspaceId: error?.workspace_id,
      details: error?.details,
    },
  )
}

export class HttpTransport implements SyncTransport {
  private readonly baseUrl: string
  private readonly token: string
  private readonly fetchImpl: typeof fetch
  private readonly timeoutMs: number

  constructor(options: HttpTransportOptions) {
    this.baseUrl = trimBaseUrl(options.baseUrl)
    this.token = options.token
    this.fetchImpl = options.fetchImpl ?? globalThis.fetch.bind(globalThis)
    this.timeoutMs = options.timeoutMs ?? 30000
  }

  conversations(): ConversationTransport {
    const root = '/api/v1/conversations'
    const thread = (id: string) => `${root}/${encodeURIComponent(id)}`
    const query = (workspaceId: string, fields: Record<string, string> = {}) =>
      new URLSearchParams({ workspace_id: workspaceId, ...fields }).toString()
    const request = async <T>(method: string, path: string, payload?: object): Promise<T> => {
      try {
        return await this.request<T>(method, path, JSON.stringify(payload),
          payload === undefined ? {} : { 'Content-Type': 'application/json' })
      } catch (error) {
        if (!(error instanceof ProtocolError)) throw error
        throw new ConversationProtocolError(error.status, error.code, error.message, {
          retryable: error.retryable, details: error.details,
        })
      }
    }
    return {
      listConversations: workspace => request('GET', `${root}?${query(workspace)}`),
      pullEvents: (workspace, id, after, limit = 100) => request('GET',
        `${thread(id)}/events?${query(workspace, { after_seq: String(after), limit: String(limit) })}`),
      postEvent: async (workspace, event) => (await request<{ event: ConversationEvent }>(
        'POST', `${root}/events`, { ...event, workspace_id: workspace },
      )).event,
      requestDeletion: async (workspace, id, deletion) => {
        const response = await request<{ deletion: ConversationTombstone; replayed: boolean }>(
          'POST', `${thread(id)}/deletions`, { ...deletion, workspace_id: workspace },
        )
        return { ...response.deletion, replayed: response.replayed }
      },
      ackDeletion: async (workspace, id, deletion) => {
        const ack = await request<Omit<ConversationDeletionAck, 'acked'>>('POST',
          `${thread(id)}/deletions/${encodeURIComponent(deletion)}/ack`, { workspace_id: workspace })
        return { ...ack, acked: ack.acked_at !== null && ack.acked_at !== undefined }
      },
      listDeletionProgress: async (workspace, id, deletion) => {
        const progress = await request<{
          deletion: ConversationTombstone
          acks: { device_id: string; acked_at: number }[] | null
          pending_device_ids: string[] | null
        }>('GET', `${thread(id)}/deletions/${encodeURIComponent(deletion)}?${query(workspace)}`)
        return [{
          ...progress.deletion,
          devices: [
            ...(progress.acks ?? []).map(ack => ({ ...ack, acked: true })),
            ...(progress.pending_device_ids ?? []).map(device_id => ({ device_id, acked: false, acked_at: null })),
          ],
        }]
      },
    }
  }

  private async request<T>(
    method: string,
    path: string,
    body?: BodyInit,
    headers: Record<string, string> = {},
  ): Promise<T> {
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), this.timeoutMs)
    try {
      const response = await this.fetchImpl(`${this.baseUrl}${path}`, {
        method,
        headers: {
          Authorization: `Bearer ${this.token}`,
          ...headers,
        },
        body,
        signal: controller.signal,
      })
      if (!response.ok) throw await parseError(response)
      return (await response.json()) as T
    } finally {
      clearTimeout(timer)
    }
  }

  async uploadObject(
    workspaceId: string,
    sha256: string,
    bytes: Uint8Array,
  ): Promise<UploadObjectResult> {
    return this.request<UploadObjectResult>(
      'PUT',
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/objects/${sha256}`,
      new Uint8Array(bytes),
      { 'Content-Type': 'application/octet-stream' },
    )
  }

  async downloadObject(workspaceId: string, sha256: string): Promise<Uint8Array> {
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), this.timeoutMs)
    try {
      const response = await this.fetchImpl(
        `${this.baseUrl}/api/v1/workspaces/${encodeURIComponent(workspaceId)}/objects/${sha256}`,
        {
          method: 'GET',
          headers: { Authorization: `Bearer ${this.token}` },
          signal: controller.signal,
        },
      )
      if (!response.ok) throw await parseError(response)
      const buffer = await response.arrayBuffer()
      return new Uint8Array(buffer)
    } finally {
      clearTimeout(timer)
    }
  }

  async submitOperation(
    workspaceId: string,
    request: OperationRequest,
  ): Promise<OperationReceipt> {
    return this.request<OperationReceipt>(
      'POST',
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/files/operations`,
      JSON.stringify(request),
      { 'Content-Type': 'application/json' },
    )
  }

  async pullEvents(
    workspaceId: string,
    stream: string,
    afterSeq: number,
  ): Promise<PullEventsResult> {
    const query = new URLSearchParams({
      stream,
      after_seq: String(afterSeq),
    })
    return this.request<PullEventsResult>(
      'GET',
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/events?${query.toString()}`,
    )
  }

  async ack(workspaceId: string, stream: string, seq: number): Promise<AckResult> {
    return this.request<AckResult>(
      'POST',
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/ack`,
      JSON.stringify({ stream, ack_seq: seq }),
      { 'Content-Type': 'application/json' },
    )
  }

  async getManifest(workspaceId: string, snapshotId?: string): Promise<ManifestResponse> {
    const query = snapshotId ? `?snapshot_id=${encodeURIComponent(snapshotId)}` : ''
    return this.request<ManifestResponse>(
      'GET',
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/manifest${query}`,
    )
  }

  async getOperation(workspaceId: string, operationId: string): Promise<OperationReceipt> {
    return this.request<OperationReceipt>(
      'GET',
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/operations/${encodeURIComponent(operationId)}`,
    )
  }

  async acquireLease(
    workspaceId: string,
    deviceId: string,
    now: number,
  ): Promise<LeaseRecord> {
    return this.request<LeaseRecord>(
      'POST',
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/lease/acquire`,
      JSON.stringify({ device_id: deviceId, requested_at: now }),
      { 'Content-Type': 'application/json' },
    )
  }

  async renewLease(
    workspaceId: string,
    lease: LeaseRecord,
    now: number,
  ): Promise<LeaseRecord> {
    return this.request<LeaseRecord>(
      'POST',
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/lease/renew`,
      JSON.stringify({
        lease_id: lease.lease_id,
        fencing_token: lease.fencing_token,
        requested_at: now,
      }),
      { 'Content-Type': 'application/json' },
    )
  }

  async releaseLease(workspaceId: string, lease: LeaseRecord): Promise<void> {
    await this.request<unknown>(
      'POST',
      `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/lease/release`,
      JSON.stringify({
        lease_id: lease.lease_id,
        fencing_token: lease.fencing_token,
      }),
      { 'Content-Type': 'application/json' },
    )
  }
}
