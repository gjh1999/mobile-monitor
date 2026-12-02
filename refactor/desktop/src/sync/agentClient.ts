/**
 * 参数化双客户端验收入口使用的本机代理契约。
 *
 * A1 的 Rust 客户端或其适配器只需在回环地址实现下列 JSON 接口，
 * refactor/tests/desktop/run_dual_client_acceptance.mjs 即可用
 * --agent-a / --agent-b 驱动两个真实客户端。
 *
 * GET  /state                    -> AgentState
 * POST /file                     {path, content_base64} -> AgentSaveResult
 * GET  /file?path=...            -> AgentFile（不存在返回 404）
 * POST /sync                     {} -> AgentSyncResult
 * POST /disconnect               {} -> AgentState
 * POST /reconnect                {} -> AgentSyncResult
 * POST /schedule                 {policy} -> AgentScheduleResult
 * POST /enter                    {} -> AgentState
 * POST /manual-merge             {} -> AgentSyncResult
 * POST /lease/acquire            {} -> AgentState
 * POST /resolve                  {conflict_id, action, merged_text_base64?} -> AgentResolveResult
 */

import type { ConflictAction, SyncPolicy } from './types.js'

export interface AgentState {
  device_id: string
  workspace_id: string
  project_dir: string
  branch: string
  phase: string
  cursor: number
  head_seq: number
  pending: unknown[]
  conflicts: Array<{ conflict_id: string; path: string; status: string }>
  lease?: { lease_id: string; fencing_token: number; expires_at: number } | null
  offline?: boolean
  last_error?: { code: string; message: string } | null
}

export interface AgentSaveResult {
  sha256: string
  size: number
  phase: string
  cursor: number
}

export interface AgentFile {
  path: string
  content_base64: string
  sha256: string
  size: number
}

export interface AgentSyncResult {
  status?: string
  applied: number
  conflicts: number
  cursor: number
  head_seq?: number
  phase: string
  elapsed_ms?: number
  submitted?: number
}

export interface AgentScheduleResult {
  policy: SyncPolicy
  next_due_at: number | null
  phase: string
}

export interface AgentResolveResult {
  conflict_id: string
  status: string
  cursor: number
  phase: string
  submitted?: number
}

export class AgentError extends Error {
  readonly status: number
  readonly body: string

  constructor(status: number, body: string) {
    super(`agent request failed: HTTP ${status} ${body}`)
    this.name = 'AgentError'
    this.status = status
    this.body = body
  }
}

function encodeBase64(bytes: Uint8Array): string {
  let binary = ''
  for (const byte of bytes) binary += String.fromCharCode(byte)
  return btoa(binary)
}

function decodeBase64(value: string): Uint8Array {
  const binary = atob(value)
  const bytes = new Uint8Array(binary.length)
  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index)
  }
  return bytes
}

export class AgentClient {
  private readonly baseUrl: string
  private readonly fetchImpl: typeof fetch
  private readonly timeoutMs: number
  private readonly decoder = new TextDecoder()

  constructor(baseUrl: string, options: { fetchImpl?: typeof fetch; timeoutMs?: number } = {}) {
    this.baseUrl = baseUrl.replace(/\/+$/, '')
    this.fetchImpl = options.fetchImpl ?? globalThis.fetch.bind(globalThis)
    this.timeoutMs = options.timeoutMs ?? 30000
  }

  private async request<T>(
    method: string,
    path: string,
    body?: unknown,
  ): Promise<T> {
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), this.timeoutMs)
    try {
      const response = await this.fetchImpl(`${this.baseUrl}${path}`, {
        method,
        headers: body === undefined ? {} : { 'Content-Type': 'application/json' },
        body: body === undefined ? undefined : JSON.stringify(body),
        signal: controller.signal,
      })
      if (!response.ok) {
        throw new AgentError(response.status, await response.text())
      }
      return (await response.json()) as T
    } finally {
      clearTimeout(timer)
    }
  }

  getState(): Promise<AgentState> {
    return this.request<AgentState>('GET', '/state')
  }

  async writeFile(path: string, text: string): Promise<AgentSaveResult> {
    const bytes = new TextEncoder().encode(text)
    return this.request<AgentSaveResult>('POST', '/file', {
      path,
      content_base64: encodeBase64(bytes),
    })
  }

  async readFile(path: string): Promise<{ text: string; sha256: string; size: number }> {
    const file = await this.request<AgentFile>(
      'GET',
      `/file?path=${encodeURIComponent(path)}`,
    )
    return {
      text: this.decoder.decode(decodeBase64(file.content_base64)),
      sha256: file.sha256,
      size: file.size,
    }
  }

  sync(): Promise<AgentSyncResult> {
    return this.request<AgentSyncResult>('POST', '/sync', {})
  }

  disconnect(): Promise<AgentState> {
    return this.request<AgentState>('POST', '/disconnect', {})
  }

  reconnect(): Promise<AgentSyncResult> {
    return this.request<AgentSyncResult>('POST', '/reconnect', {})
  }

  setPolicy(policy: SyncPolicy): Promise<AgentScheduleResult> {
    return this.request<AgentScheduleResult>('POST', '/schedule', { policy })
  }

  enterProject(): Promise<AgentState> {
    return this.request<AgentState>('POST', '/enter', {})
  }

  manualMerge(): Promise<AgentSyncResult> {
    return this.request<AgentSyncResult>('POST', '/manual-merge', {})
  }

  acquireLease(): Promise<AgentState> {
    return this.request<AgentState>('POST', '/lease/acquire', {})
  }

  resolve(
    conflictId: string,
    action: ConflictAction,
    mergedText?: string,
  ): Promise<AgentResolveResult> {
    return this.request<AgentResolveResult>('POST', '/resolve', {
      conflict_id: conflictId,
      action,
      ...(mergedText !== undefined
        ? { merged_text_base64: encodeBase64(new TextEncoder().encode(mergedText)) }
        : {}),
    })
  }
}
