#!/usr/bin/env node
/**
 * 回环验收代理：把真实 `lanxi-sync` CLI 暴露为双客户端入口的 HTTP 契约。
 *
 * 设计约束：
 * - 本代理只执行真实 CLI（init/status/sync）并转发 HTTP；不保存、不注入、
 *   不伪造同步状态。`/state` 与 `/sync` 的字段全部来自 CLI 的 `--json` 输出。
 * - 断线通过本代理自己的 TCP 转发层模拟：断开时直接销毁新连接，CLI 观察到
 *   真实的连接失败；重连后请求原样转发到真实服务。
 * - 调度、进入项目、独立租约与冲突解决接口全部转发到真实 CLI 的
 *   config/enter/lease/conflict/merge 命令；代理不缓存或伪造这些状态。
 *   CLI 调用失败时返回真实退出码与 stderr，由验收用例判定。
 *
 * 单独运行（供外部驱动）：
 *   node lanxi_sync_agent.mjs --lanxi-sync <exe> --project-dir <dir> \
 *     --device-id device_A --token token-A --server-url http://127.0.0.1:<服务端口> \
 *     --workspace workspace_W --branch main [--address-file <file>] [--log-dir <dir>]
 */

import { createServer, request as createHttpRequest } from 'node:http'
import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { appendFile, mkdir, readFile, stat, unlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))

export function sha256Hex(bytes) {
  return createHash('sha256').update(bytes).digest('hex')
}

function round(value) {
  return Math.round(value * 100) / 100
}

async function sha256File(path) {
  return sha256Hex(await readFile(path))
}

async function pathExists(path) {
  try {
    await stat(path)
    return true
  } catch {
    return false
  }
}

function safeRelativePath(path) {
  if (typeof path !== 'string' || path.length === 0 || path.length > 4096) {
    throw new Error(`非法路径: ${String(path)}`)
  }
  if (path.startsWith('/') || path.includes('\\') || path.includes('\0') || path.includes(':')) {
    throw new Error(`路径必须是 POSIX 风格相对路径: ${path}`)
  }
  for (const component of path.split('/')) {
    if (!component || component === '.' || component === '..') {
      throw new Error(`路径包含空、. 或 .. 组件: ${path}`)
    }
  }
  return path
}

function localPath(projectDir, relative) {
  return join(projectDir, ...safeRelativePath(relative).split('/'))
}

/**
 * 运行一个外部进程并收集输出。exit code 通过结果返回，不在这里抛错，
 * 因为 sync 的 2/3 是本验收要观察的正常业务结果。
 */
export function runProcess(command, args, options = {}) {
  return new Promise((resolvePromise) => {
    const started = performance.now()
    let stdout = ''
    let stderr = ''
    let child
    try {
      child = spawn(command, args, {
        cwd: options.cwd,
        env: options.env ?? process.env,
        windowsHide: true,
        shell: options.shell ?? false,
        stdio: ['ignore', 'pipe', 'pipe'],
      })
    } catch (error) {
      resolvePromise({
        code: -1,
        stdout,
        stderr: String(error),
        elapsed_ms: round(performance.now() - started),
        timed_out: false,
      })
      return
    }
    const timer = setTimeout(
      () => {
        timedOut = true
        child.kill('SIGKILL')
      },
      options.timeoutMs ?? 120000,
    )
    let timedOut = false
    child.stdout.on('data', (chunk) => {
      stdout += chunk.toString('utf8')
    })
    child.stderr.on('data', (chunk) => {
      stderr += chunk.toString('utf8')
    })
    child.once('error', (error) => {
      clearTimeout(timer)
      resolvePromise({
        code: -1,
        stdout,
        stderr: `${stderr}${String(error)}`,
        elapsed_ms: round(performance.now() - started),
        timed_out: timedOut,
      })
    })
    child.once('close', (code) => {
      clearTimeout(timer)
      resolvePromise({
        code: code ?? -1,
        stdout,
        stderr,
        elapsed_ms: round(performance.now() - started),
        timed_out: timedOut,
      })
    })
  })
}

/** 建立独立的 Git 项目；已存在的仓库只核对分支。 */
export async function ensureGitProject(projectDir, branch = 'main') {
  await mkdir(projectDir, { recursive: true })
  const exists = await pathExists(join(projectDir, '.git'))
  if (!exists) {
    const init = await runProcess('git', ['init', '-q', '-b', branch], { cwd: projectDir })
    if (init.code !== 0) throw new Error(`git init 失败: ${init.stderr || init.stdout}`)
  }
  const head = await runProcess('git', ['rev-parse', '--verify', 'HEAD'], { cwd: projectDir })
  if (head.code !== 0) {
    const commit = await runProcess(
      'git',
      [
        '-c',
        'user.name=lanxi-acceptance',
        '-c',
        'user.email=lanxi-acceptance@example.invalid',
        'commit',
        '-q',
        '--allow-empty',
        '-m',
        'init',
      ],
      { cwd: projectDir },
    )
    if (commit.code !== 0) throw new Error(`git commit 失败: ${commit.stderr || commit.stdout}`)
  }
  const branchResult = await runProcess('git', ['rev-parse', '--abbrev-ref', 'HEAD'], {
    cwd: projectDir,
  })
  if (branchResult.code !== 0) throw new Error(`git branch 查询失败: ${branchResult.stderr}`)
  const actual = branchResult.stdout.trim()
  if (actual !== branch) throw new Error(`Git 分支 ${actual} 与登记分支 ${branch} 不符`)
  return actual
}

async function readJsonBody(request) {
  const chunks = []
  for await (const chunk of request) chunks.push(chunk)
  if (chunks.length === 0) return {}
  return JSON.parse(Buffer.concat(chunks).toString('utf8'))
}

function sendJson(response, status, payload) {
  const body = JSON.stringify(payload)
  response.writeHead(status, {
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': Buffer.byteLength(body),
  })
  response.end(body)
}

function listen(server) {
  return new Promise((resolvePromise, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => resolvePromise(server.address()))
  })
}

function closeServer(server) {
  return new Promise((resolvePromise, reject) =>
    server.close((error) => (error ? reject(error) : resolvePromise())),
  )
}

const SUPPORTED_ROUTES = [
  'GET /healthz',
  'GET /capabilities',
  'GET /state',
  'POST /file',
  'GET /file',
  'POST /delete',
  'POST /sync',
  'POST /disconnect',
  'POST /reconnect',
  'POST /schedule',
  'POST /enter',
  'POST /manual-merge',
  'GET /conflicts',
  'POST /lease/acquire',
  'POST /lease/renew',
  'POST /lease/release',
  'POST /lease/status',
  'POST /resolve',
]

const LIMITATIONS = [
  {
    area: 'schedule',
    note: '四档策略与 next_due_at 由真实 CLI config/status 持久化；sync --scheduled 才会按到期时间跳过，普通 sync 与 merge 不跳过。',
  },
  {
    area: 'enter',
    note: 'on-enter 由真实 CLI enter --delay-ms 在进程内等待后同步；代理不另设计时器。',
  },
  {
    area: 'lease',
    note: '租约 TTL 由 CLI 固定为 30 秒；独立续租/释放直接调用真实 CLI，代理不延长或伪造租约。',
  },
  {
    area: 'resolve',
    note: '冲突解决调用真实 CLI conflict list/resolve；resolve 后代理再执行一次真实 sync，使 keep-local/merge 以最新远端基线重新提交。',
  },
]

/**
 * 创建一台回环验收代理。
 *
 * @param {object} options
 * @param {string} options.cliPath       真实 lanxi-sync 可执行文件
 * @param {string} options.projectDir    独立 Git 项目目录
 * @param {string} options.deviceId      设备 ID
 * @param {string} options.token         设备令牌
 * @param {string} options.upstreamUrl   真实 Go 服务地址（http://...）
 * @param {string} options.workspaceId   工作区 ID
 * @param {string} [options.branch]      登记分支，默认 main
 * @param {string} [options.logDir]      代理请求日志与 CLI 调用日志目录
 */
export async function createLanxiSyncAgent(options) {
  const cliPath = resolve(options.cliPath)
  const projectDir = resolve(options.projectDir)
  const upstreamUrl = options.upstreamUrl.replace(/\/+$/, '')
  const branch = options.branch ?? 'main'
  const logDir = options.logDir ? resolve(options.logDir) : null
  if (logDir) await mkdir(logDir, { recursive: true })

  const cliSha256 = await sha256File(cliPath)
  const cliSize = (await stat(cliPath)).size
  const help = await runProcess(cliPath, ['--help'], { timeoutMs: 15000 })

  const state = { connected: true, lastError: null }
  let proxyUrl = null
  const proxyLog = logDir ? join(logDir, 'proxy-requests.jsonl') : null
  const cliLog = logDir ? join(logDir, 'cli-calls.jsonl') : null
  const startedAt = new Date().toISOString()

  async function appendLog(path, entry) {
    if (!path) return
    await appendFile(path, `${JSON.stringify(entry)}\n`)
  }

  function redactedArgs(args) {
    const output = []
    for (let index = 0; index < args.length; index += 1) {
      if (index > 0 && args[index - 1] === '--token') {
        output.push('***')
      } else {
        output.push(args[index])
      }
    }
    return output
  }

  async function cliCall(args) {
    const result = await runProcess(cliPath, args, { cwd: projectDir })
    await appendLog(cliLog, {
      at: new Date().toISOString(),
      args: redactedArgs(args),
      exit_code: result.code,
      elapsed_ms: result.elapsed_ms,
      timed_out: result.timed_out,
      stdout: result.stdout,
      stderr: result.stderr,
    })
    return result
  }

  async function readStatus() {
    const result = await cliCall(['status', '--project-dir', projectDir, '--json'])
    if (result.code !== 0) {
      throw new Error(`lanxi-sync status 退出码 ${result.code}: ${result.stderr || result.stdout}`)
    }
    return JSON.parse(result.stdout)
  }

  function parseCliJson(result) {
    try {
      return JSON.parse(result.stdout)
    } catch {
      return null
    }
  }

  /** 执行一条真实 CLI 命令并保留原始退出码、stdout 与 stderr。 */
  async function cliJson(args) {
    const result = await cliCall(args)
    return { ...result, value: parseCliJson(result) }
  }

  function derivePhase(status) {
    if (!state.connected) return 'offline'
    if (!status) return 'unknown'
    if (status.branch_ok === false) return 'paused'
    if ((status.conflicts ?? []).length > 0) return 'conflict'
    if ((status.pending ?? []).length > 0) return 'waiting'
    return 'synced'
  }

  function normalizeState(status) {
    return {
      device_id: status.device_id,
      workspace_id: status.workspace_id,
      project_dir: status.project_dir,
      branch: status.registered_branch,
      phase: derivePhase(status),
      cursor: status.cursor,
      last_ack: status.last_ack,
      head_seq: null,
      pending: status.pending ?? [],
      conflicts: (status.conflicts ?? []).map((conflict) => ({
        conflict_id: String(conflict.id),
        path: conflict.path,
        status: conflict.resolved ? 'resolved' : 'open',
        local_sha256: conflict.local_sha256,
        remote_sha256: conflict.remote_sha256,
        local_copy: conflict.local_copy,
        remote_copy: conflict.remote_copy,
        remote_deleted: conflict.remote_deleted,
        reason: conflict.reason,
      })),
      baselines: status.baselines ?? [],
      local_files: status.local_files ?? [],
      sqlite_version: status.sqlite_version,
      branch_ok: status.branch_ok,
      branch_state: status.branch_state,
      current_branch: status.current_branch ?? null,
      paused_reason: status.paused_reason,
      unfinished_applications: status.unfinished_applications,
      schedule: status.schedule ?? null,
      lease: status.lease ?? null,
      ack_log: status.ack_log ?? [],
      offline: !state.connected,
      last_error: state.lastError,
    }
  }

  async function runSync(options = {}) {
    const started = performance.now()
    const command = options.merge ? 'merge' : 'sync'
    const args = [command, '--project-dir', projectDir]
    if (options.scheduled) args.push('--scheduled')
    if (options.manual) args.push('--manual')
    args.push('--json')
    const result = await cliCall(args)
    let parsed
    try {
      parsed = JSON.parse(result.stdout)
    } catch (error) {
      throw new Error(
        `lanxi-sync ${command} 退出码 ${result.code}，stdout 不是 JSON: ${String(
          error,
        )}；stderr=${result.stderr.slice(0, 500)}`,
      )
    }
    const report = parsed.report ?? {}
    const status = parsed.status ?? (await readStatus())
    const skipped = Boolean(parsed.skipped)
    state.lastError =
      (report.errors ?? []).length > 0
        ? { code: 'sync_errors', message: report.errors.join('; ') }
        : result.code === 0
          ? null
          : { code: `exit_${result.code}`, message: result.stderr.trim() }
    return {
      command,
      status: report.paused
        ? 'paused'
        : skipped
          ? 'skipped'
          : result.code === 0
            ? 'complete'
            : 'error',
      skipped,
      reason: parsed.reason ?? null,
      manual: Boolean(report.manual),
      schedule: parsed.schedule ?? status.schedule ?? null,
      applied: report.events_applied ?? 0,
      conflicts: report.conflicts ?? 0,
      cursor: status.cursor,
      last_ack: status.last_ack,
      head_seq: null,
      phase: derivePhase(status),
      elapsed_ms: round(performance.now() - started),
      submitted: report.uploads_committed ?? 0,
      exit_code: result.code,
      report,
      state: normalizeState(status),
      ...options.extra,
    }
  }

  /* ---------------- 真实服务的 TCP 转发层（断线模拟） ---------------- */

  const upstream = new URL(upstreamUrl)
  const proxy = createServer((request, response) => {
    if (!state.connected) {
      request.socket.destroy()
      return
    }
    const started = performance.now()
    const upstreamRequest = createHttpRequest(
      {
        protocol: upstream.protocol,
        hostname: upstream.hostname,
        port: upstream.port || 80,
        method: request.method,
        path: request.url,
        headers: { ...request.headers, host: upstream.host },
      },
      (upstreamResponse) => {
        response.writeHead(upstreamResponse.statusCode ?? 502, upstreamResponse.headers)
        upstreamResponse.pipe(response)
        upstreamResponse.once('end', () => {
          appendLog(proxyLog, {
            at: new Date().toISOString(),
            method: request.method,
            path: request.url,
            status: upstreamResponse.statusCode ?? 0,
            elapsed_ms: round(performance.now() - started),
          })
        })
      },
    )
    upstreamRequest.once('error', (error) => {
      appendLog(proxyLog, {
        at: new Date().toISOString(),
        method: request.method,
        path: request.url,
        status: 0,
        error: String(error),
        elapsed_ms: round(performance.now() - started),
      })
      if (!response.headersSent) {
        response.writeHead(502, { 'Content-Type': 'application/json; charset=utf-8' })
      }
      response.end(JSON.stringify({ error: 'upstream_unreachable', detail: String(error) }))
    })
    request.pipe(upstreamRequest)
  })
  proxy.on('connection', (socket) => {
    if (!state.connected) socket.destroy()
  })
  const proxyAddress = await listen(proxy)
  proxyUrl = `http://127.0.0.1:${proxyAddress.port}`

  /* ---------------- CLI 初始化 ---------------- */

  await mkdir(projectDir, { recursive: true })
  const initArgs = [
    'init',
    '--project-dir',
    projectDir,
    '--device-id',
    options.deviceId,
    '--server-url',
    proxyUrl,
    '--workspace-id',
    options.workspaceId,
    '--branch',
    branch,
    '--token',
    options.token,
  ]
  const init = await cliCall(initArgs)
  if (init.code !== 0) {
    await closeServer(proxy)
    throw new Error(`lanxi-sync init 失败（${init.code}）: ${init.stderr || init.stdout}`)
  }

  /* ---------------- 代理接口 ---------------- */

  function capabilities() {
    return {
      agent: 'lanxi-sync-real-cli',
      started_at: startedAt,
      cli: {
        path: cliPath,
        sha256: cliSha256,
        size: cliSize,
        help: help.stdout.trim() || help.stderr.trim(),
      },
      project_dir: projectDir,
      device_id: options.deviceId,
      workspace_id: options.workspaceId,
      branch,
      upstream_url: upstreamUrl,
      proxy_url: proxyUrl,
      supported: SUPPORTED_ROUTES,
      unsupported: [],
      limitations: LIMITATIONS,
      notes: [
        'POST /manual-merge 执行真实 lanxi-sync merge，仍由 CLI 校验登记分支与写租约。',
        'POST /schedule、POST /enter、租约与冲突接口分别转发到真实 CLI 的 config/enter/lease/conflict 命令。',
        '断线由本代理的 TCP 转发层模拟；恢复后请求原样转发到真实服务。',
        '所有状态字段来自 lanxi-sync status/sync/config/lease/conflict 的 --json 输出，代理不保存或伪造同步状态。',
      ],
    }
  }

  const LEASE_ACTIONS = new Set(['acquire', 'renew', 'release', 'status'])
  const CONFLICT_ACTIONS = new Set([
    'keep-local',
    'keep-remote',
    'merge',
    'accept-delete',
  ])

  async function runLease(action) {
    if (!LEASE_ACTIONS.has(action)) {
      return {
        ok: false,
        action,
        exit_code: null,
        error: `未知 lease 动作 ${action}；可选 acquire|renew|release|status`,
        lease: null,
        state: null,
      }
    }
    const result = await cliJson(['lease', action, '--project-dir', projectDir, '--json'])
    let status = null
    try {
      status = await readStatus()
    } catch {
      status = null
    }
    const value = result.value ?? {}
    return {
      ok: result.code === 0 && Boolean(result.value),
      action,
      exit_code: result.code,
      lease: value.lease ?? null,
      payload: result.value,
      stdout: result.stdout.trim(),
      stderr: result.stderr.trim(),
      ...(result.code === 0
        ? {}
        : { error: result.stderr.trim() || result.stdout.trim() || `exit_${result.code}` }),
      state: status ? normalizeState(status) : null,
    }
  }

  async function runSchedule(policy) {
    const result = await cliJson([
      'config',
      '--project-dir',
      projectDir,
      '--policy',
      String(policy),
      '--json',
    ])
    let status = null
    try {
      status = await readStatus()
    } catch {
      status = null
    }
    const value = result.value ?? {}
    return {
      ok: result.code === 0 && Boolean(result.value),
      policy: value.policy ?? null,
      schedule: value.schedule ?? status?.schedule ?? null,
      next_due_at: value.schedule?.next_due_at ?? null,
      exit_code: result.code,
      stdout: result.stdout.trim(),
      stderr: result.stderr.trim(),
      ...(result.code === 0 ? {} : { error: result.stderr.trim() || result.stdout.trim() }),
      state: status ? normalizeState(status) : null,
    }
  }

  async function runEnter(delayMs) {
    const started = performance.now()
    const result = await cliJson([
      'enter',
      '--project-dir',
      projectDir,
      '--delay-ms',
      String(delayMs),
      '--json',
    ])
    const value = result.value ?? {}
    let status = value.status ?? null
    if (!status) {
      try {
        status = await readStatus()
      } catch {
        status = null
      }
    }
    return {
      ok: result.code === 0 && Boolean(result.value),
      entered: Boolean(value.entered),
      skipped: Boolean(value.skipped),
      reason: value.reason ?? null,
      delay_ms: delayMs,
      sync_after_ms: value.sync_after_ms ?? null,
      elapsed_ms: round(performance.now() - started),
      schedule: value.schedule ?? status?.schedule ?? null,
      report: value.report ?? null,
      exit_code: result.code,
      stdout: result.stdout.trim(),
      stderr: result.stderr.trim(),
      ...(result.code === 0 ? {} : { error: result.stderr.trim() || result.stdout.trim() }),
      state: status ? normalizeState(status) : null,
    }
  }

  async function runConflictList() {
    const result = await cliJson(['conflict', 'list', '--project-dir', projectDir, '--json'])
    const value = result.value ?? {}
    let status = null
    try {
      status = await readStatus()
    } catch {
      status = null
    }
    return {
      ok: result.code === 0 && Boolean(result.value),
      conflicts: value.conflicts ?? [],
      exit_code: result.code,
      stdout: result.stdout.trim(),
      stderr: result.stderr.trim(),
      ...(result.code === 0 ? {} : { error: result.stderr.trim() || result.stdout.trim() }),
      state: status ? normalizeState(status) : null,
    }
  }

  async function runResolve(conflictId, action, mergedBytes) {
    if (!CONFLICT_ACTIONS.has(action)) {
      return {
        ok: false,
        exit_code: null,
        error: `未知冲突处理动作 ${action}；可选 keep-local|keep-remote|merge|accept-delete`,
        resolve: null,
        sync: null,
        state: null,
      }
    }
    let mergedPath = null
    let mergedSha256 = null
    try {
      if (mergedBytes) {
        mergedSha256 = sha256Hex(mergedBytes)
        mergedPath = join(
          tmpdir(),
          `lanxi-merge-${process.pid}-${Date.now()}-${Math.random().toString(16).slice(2, 8)}.bytes`,
        )
        await writeFile(mergedPath, mergedBytes)
      }
      const args = [
        'conflict',
        'resolve',
        '--project-dir',
        projectDir,
        '--conflict-id',
        String(conflictId),
        '--action',
        action,
      ]
      if (mergedPath) args.push('--file', mergedPath)
      args.push('--json')
      const result = await cliJson(args)
      if (result.code !== 0) {
        let status = null
        try {
          status = await readStatus()
        } catch {
          status = null
        }
        return {
          ok: false,
          conflict_id: String(conflictId),
          action,
          exit_code: result.code,
          error: result.stderr.trim() || result.stdout.trim() || `exit_${result.code}`,
          resolve: null,
          sync: null,
          state: status ? normalizeState(status) : null,
        }
      }
      let sync = null
      let syncError = null
      try {
        sync = await runSync({ extra: { after_resolve: true } })
      } catch (error) {
        syncError = String(error?.stack ?? error)
      }
      let status = sync?.state ?? null
      if (!status) {
        try {
          status = normalizeState(await readStatus())
        } catch {
          status = null
        }
      }
      return {
        ok: true,
        conflict_id: String(conflictId),
        action,
        exit_code: 0,
        resolve: result.value,
        merged_sha256: mergedSha256,
        sync,
        sync_error: syncError,
        state: status,
      }
    } finally {
      if (mergedPath) {
        try {
          await unlink(mergedPath)
        } catch {
          // 临时合并结果只在本进程内使用；删除失败不影响验收结论。
        }
      }
    }
  }

  async function deleteLocalFile(relative) {
    const target = localPath(projectDir, relative)
    if (!(await pathExists(target))) {
      return { path: relative, deleted: false, existed: false, error: 'file_not_found' }
    }
    await unlink(target)
    const status = await readStatus()
    return {
      path: relative,
      deleted: true,
      existed: true,
      sha256: null,
      phase: derivePhase(status),
      cursor: status.cursor,
    }
  }

  const server = createServer(async (request, response) => {
    try {
      const url = new URL(request.url, 'http://127.0.0.1')
      const route = `${request.method} ${url.pathname}`

      if (route === 'GET /healthz') {
        return sendJson(response, 200, {
          status: 'ready',
          cli: 'lanxi-sync',
          connected: state.connected,
        })
      }

      if (route === 'GET /capabilities') {
        return sendJson(response, 200, capabilities())
      }

      if (route === 'GET /state') {
        const status = await readStatus()
        return sendJson(response, 200, normalizeState(status))
      }

      if (route === 'POST /file') {
        const body = await readJsonBody(request)
        const bytes = Buffer.from(body.content_base64 ?? '', 'base64')
        const target = localPath(projectDir, body.path)
        await mkdir(dirname(target), { recursive: true })
        await writeFile(target, bytes)
        const status = await readStatus()
        return sendJson(response, 200, {
          path: body.path,
          sha256: sha256Hex(bytes),
          size: bytes.length,
          phase: derivePhase(status),
          cursor: status.cursor,
        })
      }

      if (route === 'GET /file') {
        const relative = url.searchParams.get('path')
        const target = localPath(projectDir, relative)
        if (!(await pathExists(target))) {
          return sendJson(response, 404, { error: 'file_not_found', path: relative })
        }
        const bytes = await readFile(target)
        return sendJson(response, 200, {
          path: relative,
          content_base64: bytes.toString('base64'),
          sha256: sha256Hex(bytes),
          size: bytes.length,
        })
      }

      if (route === 'POST /delete') {
        const body = await readJsonBody(request)
        return sendJson(response, 200, await deleteLocalFile(body.path))
      }

      if (route === 'POST /sync') {
        return sendJson(response, 200, await runSync())
      }

      if (route === 'POST /disconnect') {
        state.connected = false
        state.lastError = { code: 'agent_disconnected', message: '回环代理已切断上游连接' }
        const status = await readStatus()
        return sendJson(response, 200, normalizeState(status))
      }

      if (route === 'POST /reconnect') {
        state.connected = true
        state.lastError = null
        return sendJson(
          response,
          200,
          await runSync({ extra: { reconnected: true, offline: false } }),
        )
      }

      if (route === 'POST /manual-merge') {
        return sendJson(
          response,
          200,
          await runSync({ merge: true, extra: { manual_trigger: true } }),
        )
      }

      if (route === 'POST /schedule') {
        const body = await readJsonBody(request)
        return sendJson(response, 200, await runSchedule(body.policy))
      }

      if (route === 'POST /enter') {
        const body = await readJsonBody(request)
        const delayMs = Number.isFinite(Number(body.delay_ms)) ? Number(body.delay_ms) : 5000
        return sendJson(response, 200, await runEnter(delayMs))
      }

      if (route === 'GET /conflicts') {
        return sendJson(response, 200, await runConflictList())
      }

      if (route.startsWith('POST /lease/')) {
        return sendJson(response, 200, await runLease(route.slice('POST /lease/'.length)))
      }

      if (route === 'POST /resolve') {
        const body = await readJsonBody(request)
        const mergedBytes =
          body.merged_text_base64 === undefined
            ? undefined
            : Buffer.from(body.merged_text_base64, 'base64')
        return sendJson(
          response,
          200,
          await runResolve(body.conflict_id, body.action, mergedBytes),
        )
      }

      return sendJson(response, 404, { error: 'route_not_found', route })
    } catch (error) {
      return sendJson(response, 500, { error: String(error?.stack ?? error) })
    }
  })

  const agentAddress = await listen(server)
  const url = `http://127.0.0.1:${agentAddress.port}`

  async function writeLocalFile(relative, content) {
    const bytes = Buffer.isBuffer(content) ? content : Buffer.from(String(content), 'utf8')
    const target = localPath(projectDir, relative)
    await mkdir(dirname(target), { recursive: true })
    await writeFile(target, bytes)
    const status = await readStatus()
    return {
      path: relative,
      sha256: sha256Hex(bytes),
      size: bytes.length,
      phase: derivePhase(status),
      cursor: status.cursor,
    }
  }

  async function readLocalFile(relative) {
    const target = localPath(projectDir, relative)
    if (!(await pathExists(target))) {
      const error = new Error(`file_not_found: ${relative}`)
      error.code = 'file_not_found'
      throw error
    }
    const bytes = await readFile(target)
    return {
      path: relative,
      bytes,
      text: bytes.toString('utf8'),
      sha256: sha256Hex(bytes),
      size: bytes.length,
    }
  }

  return {
    url,
    proxyUrl,
    projectDir,
    capabilities,
    writeFile: writeLocalFile,
    readFile: readLocalFile,
    deleteFile: deleteLocalFile,
    getState: async () => normalizeState(await readStatus()),
    sync: () => runSync(),
    scheduledSync: () => runSync({ scheduled: true }),
    disconnect: async () => {
      state.connected = false
      state.lastError = { code: 'agent_disconnected', message: '回环代理已切断上游连接' }
      return normalizeState(await readStatus())
    },
    reconnect: async () => {
      state.connected = true
      state.lastError = null
      return runSync({ extra: { reconnected: true, offline: false } })
    },
    setPolicy: runSchedule,
    enterProject: runEnter,
    listConflicts: runConflictList,
    lease: runLease,
    resolveConflict: runResolve,
    manualMerge: () => runSync({ merge: true, extra: { manual_trigger: true } }),
    close: async () => {
      await closeServer(server)
      await closeServer(proxy)
    },
  }
}

/* ------------------------------------------------------------------ */
/* 单独运行入口                                                        */
/* ------------------------------------------------------------------ */

function parseStandaloneArgs(argv) {
  const args = {}
  for (let index = 0; index < argv.length; index += 1) {
    const flag = argv[index]
    const value = argv[index + 1]
    switch (flag) {
      case '--lanxi-sync':
        args.cliPath = value
        index += 1
        break
      case '--project-dir':
        args.projectDir = value
        index += 1
        break
      case '--device-id':
        args.deviceId = value
        index += 1
        break
      case '--token':
        args.token = value
        index += 1
        break
      case '--server-url':
        args.upstreamUrl = value
        index += 1
        break
      case '--workspace':
        args.workspaceId = value
        index += 1
        break
      case '--branch':
        args.branch = value
        index += 1
        break
      case '--log-dir':
        args.logDir = value
        index += 1
        break
      case '--address-file':
        args.addressFile = value
        index += 1
        break
      case '--help':
        console.log(
          'node lanxi_sync_agent.mjs --lanxi-sync <exe> --project-dir <dir> --device-id <id> --token <token> --server-url <url> --workspace <id> [--branch main] [--log-dir <dir>] [--address-file <file>]',
        )
        process.exit(0)
        break
      default:
        throw new Error(`未知参数: ${flag}`)
    }
  }
  for (const required of ['cliPath', 'projectDir', 'deviceId', 'token', 'upstreamUrl', 'workspaceId']) {
    if (!args[required]) throw new Error(`缺少参数 ${required}`)
  }
  return args
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const args = parseStandaloneArgs(process.argv.slice(2))
  const agent = await createLanxiSyncAgent(args)
  console.log(`lanxi-sync agent listening on ${agent.url} (proxy ${agent.proxyUrl})`)
  if (args.addressFile) {
    await writeFile(resolve(args.addressFile), `${agent.url}\n`)
  }
  const shutdown = async () => {
    await agent.close()
    process.exit(0)
  }
  process.on('SIGINT', shutdown)
  process.on('SIGTERM', shutdown)
}
