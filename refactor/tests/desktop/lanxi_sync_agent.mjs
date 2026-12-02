#!/usr/bin/env node
/**
 * 回环验收代理：把真实 `lanxi-sync` CLI 暴露为双客户端入口的 HTTP 契约。
 *
 * 设计约束：
 * - 本代理只执行真实 CLI（init/status/sync）并转发 HTTP；不保存、不注入、
 *   不伪造同步状态。`/state` 与 `/sync` 的字段全部来自 CLI 的 `--json` 输出。
 * - 断线通过本代理自己的 TCP 转发层模拟：断开时直接销毁新连接，CLI 观察到
 *   真实的连接失败；重连后请求原样转发到真实服务。
 * - CLI 尚无对应命令的调度、独立租约与冲突解决接口返回 501，并给出最小上游
 *   接口请求；验收结果把这些项单列待验，不用测试替身顶替。
 *
 * 单独运行（供外部驱动）：
 *   node lanxi_sync_agent.mjs --lanxi-sync <exe> --project-dir <dir> \
 *     --device-id device_A --token token-A --server-url http://127.0.0.1:<服务端口> \
 *     --workspace workspace_W --branch main [--address-file <file>] [--log-dir <dir>]
 */

import { createServer, request as createHttpRequest } from 'node:http'
import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { appendFile, mkdir, readFile, stat, writeFile } from 'node:fs/promises'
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

const UNSUPPORTED = [
  {
    operation: 'POST /schedule',
    reason: 'lanxi-sync CLI 没有四档调度配置，也没有下次到期时间或策略视图。',
    upstream_request:
      'lanxi-sync config --project-dir <dir> --policy high|12h|24h|on-enter --json；或 status --json 增加 policy/next_due_at，并让 sync 按策略决定是否上传。',
  },
  {
    operation: 'POST /enter',
    reason: 'lanxi-sync CLI 没有“进入项目”事件或进入后延迟同步。',
    upstream_request:
      'lanxi-sync enter --project-dir <dir> --json（记录进入时间并按策略触发同步），或由桌面进程在进入项目时直接调用 sync。',
  },
  {
    operation: 'POST /lease/acquire',
    reason: 'CLI 只在 sync 内部隐式取得并释放租约，没有独立写权命令或租约视图。',
    upstream_request:
      'lanxi-sync lease acquire|renew|release --project-dir <dir> --json，返回 lease_id、fencing_token、expires_at；或 status --json 增加当前租约字段。',
  },
  {
    operation: 'POST /resolve',
    reason: 'CLI 只留存冲突双方并阻止该路径继续自动上传，没有列出/解决冲突命令。',
    upstream_request:
      'lanxi-sync conflict list --project-dir <dir> --json；lanxi-sync conflict resolve --conflict-id <id> --action keep-local|keep-remote|merge|accept-delete [--file <merged>] --json，解决后以最新远端版本为基线重新提交。',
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
      paused_reason: status.paused_reason,
      unfinished_applications: status.unfinished_applications,
      ack_log: status.ack_log ?? [],
      offline: !state.connected,
      last_error: state.lastError,
    }
  }

  async function runSync(extra = {}) {
    const started = performance.now()
    const result = await cliCall(['sync', '--project-dir', projectDir, '--json'])
    let parsed
    try {
      parsed = JSON.parse(result.stdout)
    } catch (error) {
      throw new Error(
        `lanxi-sync sync 退出码 ${result.code}，stdout 不是 JSON: ${String(
          error,
        )}；stderr=${result.stderr.slice(0, 500)}`,
      )
    }
    const report = parsed.report ?? {}
    const status = parsed.status ?? (await readStatus())
    state.lastError =
      (report.errors ?? []).length > 0
        ? { code: 'sync_errors', message: report.errors.join('; ') }
        : result.code === 0
          ? null
          : { code: `exit_${result.code}`, message: result.stderr.trim() }
    return {
      status: report.paused ? 'paused' : result.code === 0 ? 'complete' : 'error',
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
      ...extra,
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
      supported: [
        'GET /state',
        'POST /file',
        'GET /file',
        'POST /sync',
        'POST /disconnect',
        'POST /reconnect',
        'POST /manual-merge',
      ],
      unsupported: UNSUPPORTED,
      notes: [
        'POST /manual-merge 执行一次真实 lanxi-sync sync；CLI 没有调度策略，因此“手动合流”与手动触发同步等价。',
        '断线由本代理的 TCP 转发层模拟；恢复后请求原样转发到真实服务。',
        '所有状态字段来自 lanxi-sync status/sync 的 --json 输出，代理不保存同步状态。',
      ],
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
        return sendJson(response, 200, await runSync({ reconnected: true, offline: false }))
      }

      if (route === 'POST /manual-merge') {
        return sendJson(
          response,
          200,
          await runSync({ manual_trigger: true, scheduling: 'unsupported_by_cli' }),
        )
      }

      const unsupported = UNSUPPORTED.find((entry) => entry.operation === route)
      if (unsupported) {
        return sendJson(response, 501, {
          error: 'unsupported_by_cli',
          operation: route,
          reason: unsupported.reason,
          upstream_request: unsupported.upstream_request,
        })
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
    getState: async () => normalizeState(await readStatus()),
    sync: () => runSync(),
    disconnect: async () => {
      state.connected = false
      state.lastError = { code: 'agent_disconnected', message: '回环代理已切断上游连接' }
      return normalizeState(await readStatus())
    },
    reconnect: async () => {
      state.connected = true
      state.lastError = null
      return runSync({ reconnected: true, offline: false })
    },
    manualMerge: () => runSync({ manual_trigger: true, scheduling: 'unsupported_by_cli' }),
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
