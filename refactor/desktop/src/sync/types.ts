/**
 * 澜汐 P1 桌面端同步状态与冲突视图的共享类型。
 *
 * 这些类型同时用于 Vue 视图和 refactor/tests/desktop 下的 Node 验收脚本。
 * 协议字段名以 refactor/docs/protocol-draft/protocol-v0.md 为准。
 */

export type SyncPolicy = 'high' | '12h' | '24h' | 'on-enter'

export const SYNC_POLICY_LABELS: Record<SyncPolicy, string> = {
  high: '高优先级',
  '12h': '每 12 小时',
  '24h': '每 24 小时',
  'on-enter': '进入后同步',
}

export const SYNC_POLICY_ORDER: SyncPolicy[] = ['high', '12h', '24h', 'on-enter']

export type SyncPhase =
  | 'synced'
  | 'waiting'
  | 'syncing'
  | 'offline'
  | 'write-failed'
  | 'conflict'
  | 'recovering'
  | 'paused'
  | 'storage-exhausted'

export const SYNC_PHASE_LABELS: Record<SyncPhase, string> = {
  synced: '已同步',
  waiting: '等待',
  syncing: '同步中',
  offline: '离线',
  'write-failed': '写盘失败',
  conflict: '冲突待解决',
  recovering: '恢复中',
  paused: '已暂停',
  'storage-exhausted': '空间不足',
}

export type WaitReason =
  | 'schedule'
  | 'lease'
  | 'debounce'
  | 'manual'
  | 'entry'
  | 'reconnect'

export const WAIT_REASON_LABELS: Record<WaitReason, string> = {
  schedule: '等待调度时间',
  lease: '等待写入权',
  debounce: '等待文件变更防抖',
  manual: '手动合流已排队',
  entry: '等待进入项目',
  reconnect: '重连后补拉',
}

export type DeviceRole = 'writer' | 'reader' | 'observer'

export const DEVICE_ROLE_LABELS: Record<DeviceRole, string> = {
  writer: '写入方',
  reader: '只读接收',
  observer: '观察者',
}

export interface ContentRef {
  sha256: string
  size: number
  /** 固定样例中的 UTF-8 文本；真实客户端可只保留哈希与大小。 */
  text?: string
  /** 原始字节，用于冲突解决与校验。 */
  bytes?: Uint8Array
}

export interface LeaseView {
  leaseId: string
  deviceId: string
  fencingToken: number
  expiresAt: number
  valid: boolean
}

export type PendingOperationType =
  | 'file.created'
  | 'file.updated'
  | 'file.deleted'
  | 'file.renamed'

export interface PendingOperation {
  operationId: string
  deviceId: string
  branch: string
  type: PendingOperationType
  path: string
  fromPath?: string
  fromBaseVersion?: number
  baseVersion: number
  sha256?: string | null
  size?: number | null
  queuedAt: number
  /** 冲突副本等路径不参与自动上传。 */
  autoUpload: boolean
  note?: string
}

export interface WriteFailureView {
  eventId: string
  stream: string
  seq: number
  path: string
  targetVersion: number
  targetSha256: string | null
  baselineSha256: string | null
  code: string
  message: string
  occurredAt: number
  /** 目标事件不能确认，游标停在上一完整事件。 */
  ackForbiddenSeq: number
  retryable: boolean
}

export interface ConflictSide {
  source: 'local' | 'remote'
  deleted: boolean
  sha256: string | null
  size: number
  text?: string
  /** 冲突副本原始字节；解决时优先使用，避免非 UTF-8 内容被文本往返破坏。 */
  bytes?: Uint8Array
  version?: number
  deviceId?: string
}

export type ConflictAction = 'keep-local' | 'keep-remote' | 'merge' | 'accept-delete'

export interface ConflictResolution {
  action: ConflictAction
  resolvedAt: number
  resultingSha256?: string | null
  operationId?: string
  baseVersion?: number
}

export interface ConflictRecord {
  conflictId: string
  workspaceId: string
  branch: string
  path: string
  /** 本地内容另存为冲突副本，排除在自动上传之外。 */
  copyPath: string
  local: ConflictSide
  remote: ConflictSide
  localBaseVersion: number
  remoteVersion: number
  eventId: string
  detectedAt: number
  status: 'open' | 'resolved'
  resolution?: ConflictResolution
  note?: string
}

export interface AppliedVersion {
  version: number
  sha256: string | null
  deleted: boolean
}

export type ApplyRecordState = 'prepared' | 'replaced' | 'committed' | 'failed'

export interface ApplyRecord {
  eventId: string
  path: string
  baselineSha256: string | null
  targetSha256: string | null
  targetVersion: number
  state: ApplyRecordState
  error?: string
}

export type ApplyRecoveryResult =
  | { kind: 'commit'; detail: string }
  | { kind: 'retry'; detail: string }
  | { kind: 'conflict'; detail: string }

export interface SnapshotEntry {
  path: string
  version: number
  sha256: string | null
  size: number
  deleted: boolean
}

export interface SnapshotEntryCheck extends SnapshotEntry {
  verified: boolean
}

export interface RecoveryView {
  kind: 'apply-record' | 'snapshot'
  label: string
  detail: string
  cursor: number
  snapshotId?: string
  snapshotSeq?: number
  afterSeq?: number
  entries?: SnapshotEntryCheck[]
  newEventSeq?: number[]
  ackAllowed: boolean
}

export interface ProjectSyncView {
  projectId: string
  displayName: string
  workspaceId: string
  branch: string
  registeredBranch: string
  deviceId: string
  peerDeviceId?: string
  role: DeviceRole
  policy: SyncPolicy
  phase: SyncPhase
  waitReason?: WaitReason
  waitDetail?: string
  nextRunAt?: number | null
  lastSuccessAt?: number | null
  cursor: number
  headSeq: number
  pending: PendingOperation[]
  conflicts: ConflictRecord[]
  writeFailure?: WriteFailureView
  recovery?: RecoveryView
  lease?: LeaseView
  ackAllowed: boolean
  updatedAt: number
}

/* ------------------------------------------------------------------ */
/* B0 固定夹具（refactor/docs/protocol-draft/fixtures.json）的只读形状 */
/* ------------------------------------------------------------------ */

export interface FixtureContent {
  text: string
  size: number
  sha256: string
}

export interface FixtureOperation {
  operation_id: string
  device_id: string
  branch: string
  type: PendingOperationType
  path: string
  base_version: number
  content_key: string | null
  sha256: string | null
  size: number
  request_digest: string
  committed: { result_version: number; event_seq: number } | null
}

export interface FixtureEvent {
  event_id: string
  stream: string
  seq: number
  device_id: string
  event_type: PendingOperationType
  path: string
  base_version: number
  new_version: number
  content_key: string | null
  sha256: string | null
  size: number
  timestamp: number
}

export interface FixtureSnapshotEntry {
  path: string
  version: number
  content_key: string | null
  sha256: string | null
  size: number
  deleted: boolean
}

export interface FixtureBundle {
  protocol_version: string
  fixture_id: string
  workspace: { workspace_id: string; branch: string }
  devices: Record<string, { role: string }>
  timeline: Record<string, number>
  initial: {
    stream: string
    head_seq: number
    path: {
      path: string
      version: number
      content_key: string
      sha256: string
      size: number
    }
    b_last_ack_seq: number
    tombstones: Array<{ path: string; version: number; deleted: boolean }>
    lease: {
      lease_id: string
      device_id: string
      fencing_token: number
      expires_at: number
    }
  }
  contents: Record<string, FixtureContent>
  operations: Record<string, FixtureOperation>
  events: Record<string, FixtureEvent>
  snapshot: {
    snapshot_id: string
    snapshot_seq: number
    head_seq: number
    retention_until: number
    entries: FixtureSnapshotEntry[]
  }
  leases: Record<
    string,
    {
      lease_id: string
      device_id: string
      fencing_token: number
      expires_at: number
    }
  >
}
