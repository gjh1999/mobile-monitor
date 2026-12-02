/**
 * 架构 6.3：冲突副本、双方内容与解决动作。
 *
 * 冲突副本以工作区、路径和事件 ID 唯一标识，排除在自动上传之外。
 * 解决后必须以最新远端基线和新的操作 ID 提交；期间远端再次变化则重新核对。
 */

import { sha256Hex } from './digest.js'
import type {
  ConflictAction,
  ConflictRecord,
  ConflictSide,
  ContentRef,
  PendingOperation,
} from './types.js'

export interface ConflictInput {
  workspaceId: string
  branch: string
  path: string
  local: ConflictSide
  remote: ConflictSide
  localBaseVersion: number
  remoteVersion: number
  eventId: string
  deviceId: string
  detectedAt: number
}

export function conflictConflictId(
  workspaceId: string,
  path: string,
  eventId: string,
): string {
  return `${workspaceId}:${path}:${eventId}`
}

export function conflictCopyPath(path: string, deviceId: string): string {
  const separator = path.lastIndexOf('.')
  if (separator <= 0) return `${path}.conflict-${deviceId}`
  return `${path.slice(0, separator)}.conflict-${deviceId}${path.slice(separator)}`
}

export function contentRefToSide(
  content: ContentRef,
  version: number,
  deviceId?: string,
): ConflictSide {
  return {
    source: 'remote',
    deleted: false,
    sha256: content.sha256,
    size: content.size,
    text: content.text,
    version,
    ...(deviceId ? { deviceId } : {}),
  }
}

export function createConflict(input: ConflictInput): ConflictRecord {
  return {
    conflictId: conflictConflictId(input.workspaceId, input.path, input.eventId),
    workspaceId: input.workspaceId,
    branch: input.branch,
    path: input.path,
    copyPath: conflictCopyPath(input.path, input.deviceId),
    local: {
      ...input.local,
      source: 'local',
      deviceId: input.deviceId,
    },
    remote: { ...input.remote, source: 'remote' },
    localBaseVersion: input.localBaseVersion,
    remoteVersion: input.remoteVersion,
    eventId: input.eventId,
    detectedAt: input.detectedAt,
    status: 'open',
  }
}

/** 冲突副本不参与自动上传。 */
export function isAutoUploadExcluded(
  path: string,
  conflicts: ConflictRecord[],
): boolean {
  return conflicts.some((conflict) => conflict.copyPath === path)
}

export interface ResolveConflictOptions {
  now?: number
  mergedText?: string
  operationId?: string
}

export interface ResolveConflictResult {
  conflict: ConflictRecord
  /** 解决后需要提交的操作；采用远端或接受删除时为空。 */
  operation?: PendingOperation
  /** 解决后本机路径应有的内容；null 表示删除。 */
  localContent: {
    sha256: string | null
    size: number
    text?: string
    bytes?: Uint8Array
  } | null
}

function operationIdFor(conflict: ConflictRecord, override?: string): string {
  const safe = conflict.conflictId.replace(/[^A-Za-z0-9._-]+/g, '-')
  return override ?? `resolve-${safe}`
}

/**
 * 解决冲突。所有提交动作都使用远端最新版本作为基线和新操作 ID。
 */
export async function resolveConflict(
  conflict: ConflictRecord,
  action: ConflictAction,
  options: ResolveConflictOptions = {},
): Promise<ResolveConflictResult> {
  if (conflict.status !== 'open') {
    throw new Error(`conflict ${conflict.conflictId} is already resolved`)
  }
  const now = options.now ?? Math.floor(Date.now() / 1000)
  const baseVersion = conflict.remoteVersion
  const remoteDeleted = conflict.remote.deleted

  switch (action) {
    case 'keep-local': {
      if (conflict.local.deleted || conflict.local.sha256 === null) {
        throw new Error('keep-local requires local content')
      }
      const operation: PendingOperation = {
        operationId: operationIdFor(conflict, options.operationId),
        deviceId: conflict.local.deviceId ?? 'local',
        branch: conflict.branch,
        type: remoteDeleted ? 'file.created' : 'file.updated',
        path: conflict.path,
        baseVersion,
        sha256: conflict.local.sha256,
        size: conflict.local.size,
        queuedAt: now,
        autoUpload: true,
        note: '冲突解决：保留本机内容，以最新远端版本为基线重新提交',
      }
      return {
        conflict: markResolved(conflict, action, now, conflict.local.sha256, operation),
        operation,
        localContent: {
          sha256: conflict.local.sha256,
          size: conflict.local.size,
          text: conflict.local.text,
          bytes: conflict.local.bytes,
        },
      }
    }
    case 'keep-remote':
    case 'accept-delete': {
      if (action === 'accept-delete' && !remoteDeleted) {
        throw new Error('accept-delete requires a remote deletion')
      }
      return {
        conflict: markResolved(conflict, action, now, conflict.remote.sha256),
        localContent: remoteDeleted
          ? null
          : {
              sha256: conflict.remote.sha256,
              size: conflict.remote.size,
              text: conflict.remote.text,
              bytes: conflict.remote.bytes,
            },
      }
    }
    case 'merge': {
      if (options.mergedText === undefined) {
        throw new Error('merge requires mergedText')
      }
      const bytes = new TextEncoder().encode(options.mergedText)
      const sha256 = await sha256Hex(bytes)
      const operation: PendingOperation = {
        operationId: operationIdFor(conflict, options.operationId),
        deviceId: conflict.local.deviceId ?? 'local',
        branch: conflict.branch,
        type: remoteDeleted ? 'file.created' : 'file.updated',
        path: conflict.path,
        baseVersion,
        sha256,
        size: bytes.byteLength,
        queuedAt: now,
        autoUpload: true,
        note: '冲突解决：合并后以最新远端版本为基线重新提交',
      }
      return {
        conflict: markResolved(conflict, action, now, sha256, operation),
        operation,
        localContent: {
          sha256,
          size: bytes.byteLength,
          text: options.mergedText,
          bytes,
        },
      }
    }
    default: {
      const exhaustive: never = action
      throw new Error(`unknown conflict action: ${String(exhaustive)}`)
    }
  }
}

function markResolved(
  conflict: ConflictRecord,
  action: ConflictAction,
  now: number,
  resultingSha256: string | null,
  operation?: PendingOperation,
): ConflictRecord {
  return {
    ...conflict,
    status: 'resolved',
    resolution: {
      action,
      resolvedAt: now,
      resultingSha256,
      ...(operation ? { operationId: operation.operationId } : {}),
      baseVersion: conflict.remoteVersion,
    },
  }
}

/**
 * 解决提交前远端再次变化：旧解决结果不能直接提交，重新登记冲突。
 */
export function reopenConflict(
  conflict: ConflictRecord,
  remote: ConflictSide,
  remoteVersion: number,
  eventId: string,
  now: number,
): ConflictRecord {
  return {
    ...conflict,
    remote: { ...remote, source: 'remote' },
    remoteVersion,
    eventId,
    detectedAt: now,
    status: 'open',
    resolution: undefined,
    note: '解决期间远端再次变化，重新核对双方内容',
  }
}

export function conflictActionLabel(action: ConflictAction): string {
  switch (action) {
    case 'keep-local':
      return '保留本机'
    case 'keep-remote':
      return '采用远端'
    case 'merge':
      return '合并后提交'
    case 'accept-delete':
      return '接受远端删除'
    default: {
      const exhaustive: never = action
      return String(exhaustive)
    }
  }
}
