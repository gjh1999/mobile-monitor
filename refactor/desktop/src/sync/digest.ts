/**
 * B0 协议 3.1/3.2：对象哈希与规范化请求摘要。
 *
 * 摘要只覆盖 workspace_id、device_id、branch、operation_id 与 operation 对象，
 * 不含 lease。对象键按 Unicode 码点升序，输出无空白 UTF-8 文本。
 */

import type { PendingOperationType } from './types.js'

const encoder = new TextEncoder()

export async function sha256Hex(data: string | Uint8Array): Promise<string> {
  const bytes = typeof data === 'string' ? encoder.encode(data) : new Uint8Array(data)
  const digest = await globalThis.crypto.subtle.digest('SHA-256', bytes)
  return Array.from(new Uint8Array(digest), (value) =>
    value.toString(16).padStart(2, '0'),
  ).join('')
}

export interface CanonicalOperation {
  type: PendingOperationType
  path: string
  base_version: number
  sha256?: string | null
  size?: number | null
  from_path?: string | null
  from_base_version?: number | null
}

export interface CanonicalRequestInput {
  workspace_id: string
  device_id: string
  branch: string
  operation_id: string
  operation: CanonicalOperation
}

function quote(value: string): string {
  let out = '"'
  for (const ch of value) {
    switch (ch) {
      case '"':
        out += '\\"'
        break
      case '\\':
        out += '\\\\'
        break
      case '\b':
        out += '\\b'
        break
      case '\f':
        out += '\\f'
        break
      case '\n':
        out += '\\n'
        break
      case '\r':
        out += '\\r'
        break
      case '\t':
        out += '\\t'
        break
      default: {
        const code = ch.codePointAt(0) ?? 0
        if (code < 0x20) {
          out += `\\u${code.toString(16).padStart(4, '0')}`
        } else {
          // 非 ASCII 字符按 UTF-8 原样输出，不做 ASCII 转义。
          out += ch
        }
      }
    }
  }
  return `${out}"`
}

function compareCodePoints(a: string, b: string): number {
  const left = Array.from(a)
  const right = Array.from(b)
  const length = Math.min(left.length, right.length)
  for (let index = 0; index < length; index += 1) {
    const diff = (left[index] ?? '').codePointAt(0)! - (right[index] ?? '').codePointAt(0)!
    if (diff !== 0) return diff
  }
  return left.length - right.length
}

function serialize(value: unknown): string {
  if (value === null || value === undefined) {
    throw new Error('canonical value must not be null')
  }
  if (typeof value === 'string') return quote(value)
  if (typeof value === 'boolean') return value ? 'true' : 'false'
  if (typeof value === 'number') {
    if (!Number.isInteger(value)) {
      throw new Error(`canonical number must be an integer: ${value}`)
    }
    return String(value)
  }
  if (Array.isArray(value)) return `[${value.map(serialize).join(',')}]`
  if (typeof value === 'object') {
    const record = value as Record<string, unknown>
    const keys = Object.keys(record)
      .filter((key) => record[key] !== null && record[key] !== undefined)
      .sort(compareCodePoints)
    return `{${keys.map((key) => `${quote(key)}:${serialize(record[key])}`).join(',')}}`
  }
  throw new Error(`unsupported canonical value: ${typeof value}`)
}

/** 按操作类型取字段；空值字段不写入。 */
export function canonicalOperation(operation: CanonicalOperation): Record<string, unknown> {
  switch (operation.type) {
    case 'file.created':
    case 'file.updated': {
      const result: Record<string, unknown> = {
        type: operation.type,
        path: operation.path,
        base_version: operation.base_version,
      }
      if (operation.sha256 !== null && operation.sha256 !== undefined) {
        result.sha256 = operation.sha256
      }
      if (operation.size !== null && operation.size !== undefined) {
        result.size = operation.size
      }
      return result
    }
    case 'file.deleted':
      return {
        type: operation.type,
        path: operation.path,
        base_version: operation.base_version,
      }
    case 'file.renamed': {
      const result: Record<string, unknown> = {
        type: operation.type,
        path: operation.path,
        base_version: operation.base_version,
      }
      if (operation.from_path !== null && operation.from_path !== undefined) {
        result.from_path = operation.from_path
      }
      if (operation.from_base_version !== null && operation.from_base_version !== undefined) {
        result.from_base_version = operation.from_base_version
      }
      if (operation.sha256 !== null && operation.sha256 !== undefined) {
        result.sha256 = operation.sha256
      }
      if (operation.size !== null && operation.size !== undefined) {
        result.size = operation.size
      }
      return result
    }
    default: {
      const exhaustive: never = operation.type
      throw new Error(`unsupported operation type: ${String(exhaustive)}`)
    }
  }
}

export function canonicalRequest(input: CanonicalRequestInput): string {
  const payload = {
    workspace_id: input.workspace_id,
    device_id: input.device_id,
    branch: input.branch,
    operation_id: input.operation_id,
    operation: canonicalOperation(input.operation),
  }
  return serialize(payload)
}

export async function requestDigest(input: CanonicalRequestInput): Promise<string> {
  return sha256Hex(canonicalRequest(input))
}

export function toCanonicalOperation(operation: {
  type: PendingOperationType
  path: string
  baseVersion: number
  sha256?: string | null
  size?: number | null
  fromPath?: string
  fromBaseVersion?: number
}): CanonicalOperation {
  return {
    type: operation.type,
    path: operation.path,
    base_version: operation.baseVersion,
    sha256: operation.sha256,
    size: operation.size,
    from_path: operation.fromPath,
    from_base_version: operation.fromBaseVersion,
  }
}
