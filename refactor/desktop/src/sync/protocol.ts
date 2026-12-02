/**
 * B0 协议草案的线上类型。字段名与 protocol-v0.md 一致。
 */

import type { PendingOperationType } from './types.js'

export interface WireOperation {
  type: PendingOperationType
  path: string
  base_version: number
  sha256?: string
  size?: number
  from_path?: string
  from_base_version?: number
}

export interface LeaseRef {
  lease_id: string
  fencing_token: number
}

export interface OperationRequest {
  operation_id: string
  branch: string
  operation: WireOperation
  lease?: LeaseRef
}

export interface OperationReceipt {
  operation_id: string
  replayed: boolean
  request_digest: string
  event_id: string
  stream: string
  seq: number
  result_version: number
  path: string
  sha256?: string | null
  size?: number | null
  committed_at: number
}

export interface FileEvent {
  event_id: string
  workspace_id?: string
  stream: string
  seq: number
  device_id: string
  event_type: PendingOperationType
  path: string
  base_version: number
  new_version: number
  sha256: string | null
  size: number
  timestamp: number
}

export interface PullEventsResult {
  workspace_id?: string
  stream: string
  events: FileEvent[]
  head_seq: number
}

export interface AckResult {
  previous_ack_seq: number
  ack_seq: number
  advanced: boolean
  head_seq: number
}

export interface UploadObjectResult {
  sha256: string
  size: number
  status: 'created' | 'existing'
  durable: boolean
}

export interface ManifestEntry {
  path: string
  version: number
  sha256: string | null
  size: number
  deleted: boolean
}

export interface ManifestResponse {
  snapshot_id: string
  snapshot_seq: number
  retention_until: number
  head_seq: number
  entries: ManifestEntry[]
  next_cursor?: number | null
}

export interface LeaseRecord {
  lease_id: string
  device_id: string
  fencing_token: number
  expires_at: number
}

export interface ErrorEnvelope {
  error: {
    code: string
    message: string
    retryable: boolean
    workspace_id?: string
    details?: Record<string, unknown>
  }
}

export class ProtocolError extends Error {
  readonly status: number
  readonly code: string
  readonly retryable: boolean
  readonly workspaceId?: string
  readonly details?: Record<string, unknown>

  constructor(
    status: number,
    code: string,
    message: string,
    options: {
      retryable?: boolean
      workspaceId?: string
      details?: Record<string, unknown>
    } = {},
  ) {
    super(message)
    this.name = 'ProtocolError'
    this.status = status
    this.code = code
    this.retryable = options.retryable ?? false
    this.workspaceId = options.workspaceId
    this.details = options.details
  }
}

export function isProtocolError(value: unknown): value is ProtocolError {
  return value instanceof ProtocolError
}

/** 桌面状态映射见 protocol-draft/README.md 的错误码表。 */
export function desktopErrorHint(code: string): string {
  switch (code) {
    case 'lease_required':
    case 'lease_expired':
    case 'lease_fenced':
      return '写入权不可用，显示对账中；等待取得写权或换主完成后重新核对'
    case 'operation_id_conflict':
      return '待核对：同一操作 ID 已有不同内容；比较原回执与本机分叉，保留双方内容'
    case 'base_version_mismatch':
      return '冲突：远端已前进；查看双方内容后选择保留、合并或接受删除'
    case 'history_expired':
    case 'object_expired':
    case 'snapshot_expired':
      return '快照对账中；等待全部路径核对，期间保留本地修改与待传任务'
    case 'storage_exhausted':
      return '空间不足，待传任务保留；释放空间或提高配额后重试'
    case 'ack_regression':
    case 'ack_ahead':
      return 'ACK 游标异常；停止自动 ACK 并记录日志'
    default:
      return `协议错误：${code}`
  }
}
