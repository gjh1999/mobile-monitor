#!/usr/bin/env node
/**
 * 真实 CLI 全栈复验入口：隔离 PostgreSQL + B0 Go 服务 + A0 lanxi-sync CLI。
 *
 * 该脚本只负责拉起环境并把真实组件接到一起，不生成同步状态：
 * 1. 把 `--server-src` 指向的 Go 服务源码复制到本次工作目录并构建；
 * 2. 用 `--pg-bin` 的 initdb/postgres 启动隔离数据库；
 * 3. 迁移、建工作区和两个设备，启动真实服务并读取实际监听地址；
 * 4. 调用 run_dual_client_acceptance.mjs --lanxi-sync，由两台回环代理驱动
 *    真实 CLI 对接真实服务；
 * 5. 写服务端最终状态、版本和源码 SHA-256 清单作为证据。
 *
 * 用法示例：
 *   node refactor/tests/desktop/run_real_cli_stack.mjs \
 *     --lanxi-sync <A0>/refactor/desktop/src-tauri/src/sync/target/debug/lanxi-sync.exe \
 *     --server-src <B0>/refactor/server \
 *     --go-bin <B0>/refactor/参测工作区-deepseek/_toolchain/go/bin/go.exe \
 *     --pg-bin <.runtime>/B0/tools/pg/pgroot2/bin
 */

import { spawn } from 'node:child_process'
import { createWriteStream } from 'node:fs'
import { cp, mkdir, readFile, readdir, stat, writeFile } from 'node:fs/promises'
import { createServer } from 'node:net'
import { dirname, join, relative, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { runProcess, sha256Hex } from './lanxi_sync_agent.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(here, '../../..')

function stamp() {
  const iso = new Date().toISOString().replace(/[-:]/g, '').replace(/\.\d+Z$/, 'Z')
  return `${iso}-${Math.random().toString(16).slice(2, 8)}`
}

function parseArgs(argv) {
  const args = {
    lanxiSync: null,
    serverSrc: null,
    serverBin: null,
    goBin: process.env.GO || 'go',
    pgBin: null,
    work: null,
    evidence: null,
    stamp: null,
    keep: false,
  }
  for (let index = 0; index < argv.length; index += 1) {
    const flag = argv[index]
    const value = argv[index + 1]
    switch (flag) {
      case '--lanxi-sync':
        args.lanxiSync = value
        index += 1
        break
      case '--server-src':
        args.serverSrc = value
        index += 1
        break
      case '--server-bin':
        args.serverBin = value
        index += 1
        break
      case '--go-bin':
        args.goBin = value
        index += 1
        break
      case '--pg-bin':
        args.pgBin = value
        index += 1
        break
      case '--work':
        args.work = value
        index += 1
        break
      case '--evidence':
        args.evidence = value
        index += 1
        break
      case '--stamp':
        args.stamp = value
        index += 1
        break
      case '--keep':
        args.keep = true
        break
      case '--help':
        console.log(
          'node run_real_cli_stack.mjs --lanxi-sync <exe> --server-src <B0 refactor/server> --go-bin <go.exe> --pg-bin <PostgreSQL bin> [--server-bin <exe>] [--work DIR] [--evidence DIR] [--stamp ID]',
        )
        process.exit(0)
        break
      default:
        throw new Error(`未知参数: ${flag}`)
    }
  }
  if (!args.lanxiSync) throw new Error('缺少 --lanxi-sync')
  if (!args.serverBin && !args.serverSrc) throw new Error('缺少 --server-src 或 --server-bin')
  if (!args.pgBin) throw new Error('缺少 --pg-bin')
  // 带路径分隔符的 Go 可执行文件按当前目录解析；裸命令名继续走 PATH。
  if (args.goBin.includes('/') || args.goBin.includes('\\')) {
    args.goBin = resolve(args.goBin)
  }
  return args
}

function freePort() {
  return new Promise((resolvePromise, reject) => {
    const server = createServer()
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => {
      const port = server.address().port
      server.close(() => resolvePromise(port))
    })
  })
}

async function waitFor(label, predicate, timeoutMs = 60000, intervalMs = 250) {
  const deadline = Date.now() + timeoutMs
  let lastError = null
  while (Date.now() < deadline) {
    try {
      const value = await predicate()
      if (value) return value
    } catch (error) {
      lastError = error
    }
    await new Promise((resolvePromise) => setTimeout(resolvePromise, intervalMs))
  }
  throw new Error(`${label} 超时${lastError ? `: ${lastError}` : ''}`)
}

async function pathExists(path) {
  try {
    await stat(path)
    return true
  } catch {
    return false
  }
}

async function walkFiles(root, current = root, output = []) {
  for (const entry of await readdir(current, { withFileTypes: true })) {
    if (entry.name === 'evidence') continue
    const path = join(current, entry.name)
    if (entry.isDirectory()) {
      await walkFiles(root, path, output)
    } else if (entry.isFile()) {
      output.push(path)
    }
  }
  return output
}

async function sourceManifest(sourceDir) {
  const files = []
  for (const path of await walkFiles(sourceDir)) {
    const bytes = await readFile(path)
    files.push({
      path: relative(sourceDir, path).split('\\').join('/'),
      size: bytes.length,
      sha256: sha256Hex(bytes),
    })
  }
  files.sort((left, right) => left.path.localeCompare(right.path))
  return files
}

function spawnLogged(command, args, options) {
  const child = spawn(command, args, {
    cwd: options.cwd,
    env: options.env ?? process.env,
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  const stream = createWriteStream(options.logPath, { flags: 'a' })
  child.stdout.pipe(stream)
  child.stderr.pipe(stream)
  return child
}

async function killTree(child) {
  if (!child || child.exitCode !== null) return
  if (process.platform === 'win32') {
    await runProcess('taskkill', ['/PID', String(child.pid), '/T', '/F'], { timeoutMs: 15000 })
  } else {
    child.kill('SIGTERM')
  }
  await Promise.race([
    new Promise((resolvePromise) => child.once('exit', resolvePromise)),
    new Promise((resolvePromise) => setTimeout(resolvePromise, 5000)),
  ])
}

async function fetchJson(url, token) {
  const response = await fetch(url, {
    headers: { Authorization: `Bearer ${token}`, Accept: 'application/json' },
  })
  if (!response.ok) throw new Error(`HTTP ${response.status} ${url}`)
  return response.json()
}

const args = parseArgs(process.argv.slice(2))
const stampValue = args.stamp ?? stamp()
const workDir = resolve(args.work ?? join(repoRoot, '.local-evidence', `c1-real-stack-${stampValue}`))
const evidenceRoot = resolve(
  args.evidence ?? join(here, 'evidence', `real-cli-${stampValue}`),
)
const stackDir = join(evidenceRoot, 'stack')
const dualEvidence = join(evidenceRoot, 'dual')
const dualWork = join(workDir, 'dual')
const stackJsonPath = join(stackDir, 'stack.json')
const stack = {
  check: 'C1 real CLI stack acceptance',
  generated_at: new Date().toISOString(),
  stamp: stampValue,
  work_dir: workDir,
  evidence_dir: evidenceRoot,
  environment: {
    node: process.version,
    platform: process.platform,
    arch: process.arch,
    cwd: process.cwd(),
  },
  components: {},
  commands: [],
  exit_codes: {},
}

let server = null
let postgres = null
let acceptanceCode = 1

try {
  await mkdir(stackDir, { recursive: true })
  await mkdir(dualEvidence, { recursive: true })
  await mkdir(workDir, { recursive: true })
  await mkdir(join(workDir, 'gocache'), { recursive: true })
  await mkdir(join(workDir, 'gopath'), { recursive: true })
  await mkdir(join(workDir, 'objects'), { recursive: true })

  const cliPath = resolve(args.lanxiSync)
  stack.components.lanxi_sync = {
    path: cliPath,
    sha256: sha256Hex(await readFile(cliPath)),
    size: (await stat(cliPath)).size,
  }
  const goVersion = await runProcess(args.goBin, ['version'], {
    timeoutMs: 15000,
    env: { ...process.env, GOTOOLCHAIN: 'local', GOWORK: 'off' },
  })
  stack.environment.go = (goVersion.stdout || goVersion.stderr).trim()

  /* ---------------- 1. Go 服务源码快照与构建 ---------------- */

  let serverBin = args.serverBin ? resolve(args.serverBin) : null
  if (!serverBin) {
    const sourceDir = resolve(args.serverSrc)
    const snapshotDir = join(workDir, 'server-src')
    await cp(sourceDir, snapshotDir, { recursive: true })
    const manifest = await sourceManifest(snapshotDir)
    await writeFile(
      join(stackDir, 'server-source-sha256.txt'),
      `${manifest.map((entry) => `${entry.sha256} *${entry.path}`).join('\n')}\n`,
    )
    stack.components.server_source = {
      original: sourceDir,
      snapshot: snapshotDir,
      files: manifest.length,
      sha256: manifest.reduce(
        (hash, entry) => sha256Hex(Buffer.from(`${hash}${entry.path}:${entry.sha256}\n`)),
        '',
      ),
    }
    const gitTop = await runProcess('git', ['rev-parse', '--show-toplevel'], { cwd: sourceDir })
    if (gitTop.code === 0) {
      const repoRootPath = gitTop.stdout.trim()
      const repoRelative = relative(repoRootPath, sourceDir).split('\\').join('/')
      const gitHead = await runProcess('git', ['rev-parse', 'HEAD'], { cwd: repoRootPath })
      const gitStatus = await runProcess('git', ['status', '--short', '--', repoRelative], {
        cwd: repoRootPath,
      })
      stack.components.server_source.git_repo = repoRootPath
      stack.components.server_source.git_path = repoRelative
      stack.components.server_source.git_head = gitHead.code === 0 ? gitHead.stdout.trim() : null
      stack.components.server_source.git_status = gitStatus.stdout
        .trim()
        .split('\n')
        .filter(Boolean)
    } else {
      stack.components.server_source.git_repo = null
      stack.components.server_source.git_head = null
      stack.components.server_source.git_status = []
    }

    serverBin = join(
      workDir,
      'bin',
      process.platform === 'win32' ? 'lanxi-server.exe' : 'lanxi-server',
    )
    await mkdir(dirname(serverBin), { recursive: true })
    const build = await runProcess(
      args.goBin,
      ['build', '-trimpath', '-o', serverBin, './cmd/lanxi-server'],
      {
        cwd: snapshotDir,
        env: {
          ...process.env,
          GOTOOLCHAIN: 'local',
          GOWORK: 'off',
          GOFLAGS: '-mod=vendor',
          GOCACHE: join(workDir, 'gocache'),
          GOPATH: join(workDir, 'gopath'),
        },
        timeoutMs: 300000,
      },
    )
    await writeFile(
      join(stackDir, 'server-build.log'),
      `command: ${args.goBin} build -o ${serverBin} ./cmd/lanxi-server\ncwd: ${snapshotDir}\nexit: ${build.code}\n\n${build.stdout}\n${build.stderr}\n`,
    )
    stack.exit_codes.server_build = build.code
    if (build.code !== 0) {
      throw new Error(`Go 服务构建失败（${build.code}）: ${build.stderr.slice(0, 1000)}`)
    }
  }
  stack.components.server_bin = {
    path: serverBin,
    sha256: sha256Hex(await readFile(serverBin)),
    size: (await stat(serverBin)).size,
  }

  /* ---------------- 2. 隔离 PostgreSQL ---------------- */

  const pgBin = resolve(args.pgBin)
  const exeSuffix = process.platform === 'win32' ? '.exe' : ''
  const pgData = join(workDir, 'pgdata')
  const pgPort = await freePort()
  const initdb = await runProcess(
    join(pgBin, `initdb${exeSuffix}`),
    ['-D', pgData, '-U', 'postgres', '-A', 'trust', '-E', 'UTF8', '--locale=C'],
    { timeoutMs: 120000 },
  )
  await writeFile(
    join(stackDir, 'postgres-init.log'),
    `exit: ${initdb.code}\n\n${initdb.stdout}\n${initdb.stderr}\n`,
  )
  stack.exit_codes.initdb = initdb.code
  if (initdb.code !== 0) {
    throw new Error(`initdb 失败（${initdb.code}）: ${initdb.stderr.slice(0, 1000)}`)
  }
  const pgLog = join(stackDir, 'postgres.log')
  postgres = spawnLogged(
    join(pgBin, `postgres${exeSuffix}`),
    [
      '-D',
      pgData,
      '-p',
      String(pgPort),
      '-c',
      'listen_addresses=127.0.0.1',
      '-c',
      'fsync=off',
    ],
    { logPath: pgLog },
  )
  const dsn = `postgres://postgres@127.0.0.1:${pgPort}/postgres?sslmode=disable`
  stack.components.postgres = {
    bin: pgBin,
    port: pgPort,
    data_dir: pgData,
    log: pgLog,
    dsn,
  }
  const pgVersion = await runProcess(join(pgBin, `postgres${exeSuffix}`), ['--version'], {
    timeoutMs: 15000,
  })
  stack.components.postgres.version = (pgVersion.stdout || pgVersion.stderr).trim()

  /* ---------------- 3. 迁移、工作区与设备 ---------------- */

  const migrate = await waitFor(
    'PostgreSQL 接受迁移连接',
    async () => {
      const result = await runProcess(
        serverBin,
        ['migrate', '-database-url', dsn],
        { timeoutMs: 30000 },
      )
      return result.code === 0 ? result : null
    },
    60000,
    500,
  )
  await writeFile(
    join(stackDir, 'server-admin.log'),
    `migrate: exit ${migrate.code}\n${migrate.stdout}\n${migrate.stderr}\n`,
  )
  stack.exit_codes.migrate = migrate.code

  const workspaceId = 'workspace_C1'
  const deviceA = 'device_C1A'
  const deviceB = 'device_C1B'
  const tokenA = 'token-C1A'
  const tokenB = 'token-C1B'
  const adminCommands = [
    [
      'admin',
      'create-workspace',
      '-database-url',
      dsn,
      '-tenant',
      'tenant_default',
      '-workspace',
      workspaceId,
      '-branch',
      'main',
      '-quota-bytes',
      '16106127360',
    ],
    [
      'admin',
      'create-device',
      '-database-url',
      dsn,
      '-tenant',
      'tenant_default',
      '-device',
      deviceA,
      '-workspace',
      workspaceId,
      '-token',
      tokenA,
    ],
    [
      'admin',
      'create-device',
      '-database-url',
      dsn,
      '-tenant',
      'tenant_default',
      '-device',
      deviceB,
      '-workspace',
      workspaceId,
      '-token',
      tokenB,
    ],
  ]
  let adminLog = ''
  for (const command of adminCommands) {
    const result = await runProcess(serverBin, command, { timeoutMs: 30000 })
    adminLog += `$ lanxi-server ${command.filter((part) => part !== tokenA && part !== tokenB).join(' ')}\nexit ${result.code}\n${result.stdout}\n${result.stderr}\n\n`
    stack.exit_codes[command[1]] = result.code
    if (result.code !== 0) throw new Error(`服务管理命令失败: ${result.stderr}`)
  }
  await writeFile(join(stackDir, 'server-admin.log'), `${await readFile(join(stackDir, 'server-admin.log'), 'utf8')}${adminLog}`)

  /* ---------------- 4. 启动真实服务 ---------------- */

  const addressFile = join(workDir, 'server-address.txt')
  const serverLog = join(stackDir, 'server.log')
  server = spawnLogged(
    serverBin,
    [
      'serve',
      '-database-url',
      dsn,
      '-objects-dir',
      join(workDir, 'objects'),
      '-listen',
      '127.0.0.1:0',
      '-address-file',
      addressFile,
      '-log-level',
      'info',
    ],
    { logPath: serverLog },
  )
  const serverUrl = await waitFor(
    '真实 Go 服务监听',
    async () => {
      if (!(await pathExists(addressFile))) return null
      const text = (await readFile(addressFile, 'utf8')).trim()
      if (!text) return null
      try {
        const health = await fetchJson(`${text}/healthz`, tokenA)
        return health.status === 'ready' ? text : null
      } catch {
        return null
      }
    },
    60000,
    250,
  )
  stack.components.server = {
    url: serverUrl,
    log: serverLog,
    pid: server.pid,
    workspace_id: workspaceId,
    devices: { a: deviceA, b: deviceB },
  }

  /* ---------------- 5. 桌面共享库 ---------------- */

  const desktopDir = join(repoRoot, 'refactor/desktop')
  const desktopLib = join(desktopDir, 'dist-lib/sync/index.js')
  const windowsNpmCli = process.env.npm_execpath ||
    join(dirname(process.execPath), 'node_modules', 'npm', 'bin', 'npm-cli.js')
  const npmCommand = process.platform === 'win32' ? process.execPath : 'npm'
  const npmPrefix = process.platform === 'win32' ? [windowsNpmCli] : []
  const npmOptions = {
    cwd: desktopDir,
    timeoutMs: 600000,
  }
  let desktopBuildLog = ''
  if (!(await pathExists(join(desktopDir, 'node_modules')))) {
    const install = await runProcess(npmCommand, [...npmPrefix, 'ci'], npmOptions)
    desktopBuildLog += `$ npm ci\nexit: ${install.code}\n${install.stdout}\n${install.stderr}\n\n`
    stack.exit_codes.npm_ci = install.code
    if (install.code !== 0) {
      throw new Error(`npm ci 失败（${install.code}）: ${install.stderr.slice(0, 1000)}`)
    }
  }
  const libBuild = await runProcess(npmCommand, [...npmPrefix, 'run', 'build:lib'], npmOptions)
  desktopBuildLog += `$ npm run build:lib\nexit: ${libBuild.code}\n${libBuild.stdout}\n${libBuild.stderr}\n`
  stack.exit_codes.build_lib = libBuild.code
  await writeFile(join(stackDir, 'desktop-build.log'), desktopBuildLog)
  if (libBuild.code !== 0) {
    throw new Error(`npm run build:lib 失败（${libBuild.code}）: ${libBuild.stderr.slice(0, 1000)}`)
  }
  if (!(await pathExists(desktopLib))) {
    throw new Error(`桌面共享库未生成: ${desktopLib}`)
  }

  /* ---------------- 6. 真实 CLI 双端验收 ---------------- */

  const acceptanceArgs = [
    join(here, 'run_dual_client_acceptance.mjs'),
    '--lanxi-sync',
    cliPath,
    '--server-url',
    serverUrl,
    '--workspace',
    workspaceId,
    '--branch',
    'main',
    '--device-a',
    deviceA,
    '--device-b',
    deviceB,
    '--token-a',
    tokenA,
    '--token-b',
    tokenB,
    '--work',
    dualWork,
    '--evidence',
    dualEvidence,
  ]
  stack.commands.push(`node ${acceptanceArgs.join(' ')}`)
  const acceptance = await runProcess(process.execPath, acceptanceArgs, {
    cwd: repoRoot,
    timeoutMs: 600000,
  })
  acceptanceCode = acceptance.code
  stack.exit_codes.acceptance = acceptance.code
  await writeFile(
    join(stackDir, 'acceptance.log'),
    `command: node ${acceptanceArgs.join(' ')}\nexit: ${acceptance.code}\n\n${acceptance.stdout}\n${acceptance.stderr}\n`,
  )
  process.stdout.write(acceptance.stdout)
  process.stderr.write(acceptance.stderr)

  /* ---------------- 6. 服务端最终状态 ---------------- */

  const manifest = await fetchJson(
    `${serverUrl}/api/v1/workspaces/${workspaceId}/manifest`,
    tokenA,
  )
  const events = await fetchJson(
    `${serverUrl}/api/v1/workspaces/${workspaceId}/events?stream=files&after_seq=0&limit=100`,
    tokenA,
  )
  await writeFile(
    join(stackDir, 'server-final-state.json'),
    `${JSON.stringify({ manifest, events }, null, 2)}\n`,
  )
  stack.components.server.final_manifest = manifest
  stack.components.server.final_event_count = events.events?.length ?? 0
} catch (error) {
  stack.error = String(error?.stack ?? error)
  console.error(error)
  acceptanceCode = acceptanceCode === 0 ? 1 : acceptanceCode
} finally {
  stack.finished_at = new Date().toISOString()
  await killTree(server)
  await killTree(postgres)
  try {
    await writeFile(stackJsonPath, `${JSON.stringify(stack, null, 2)}\n`)
  } catch (error) {
    console.error(`写 stack.json 失败: ${error}`)
  }
  const summary = [
    `C1 real CLI stack — ${acceptanceCode === 0 ? 'ALL PASSED' : 'FAILED'}`,
    `work: ${workDir}`,
    `evidence: ${evidenceRoot}`,
    `stack: ${stackJsonPath}`,
  ]
  console.log(`\n${summary.join('\n')}`)
}

process.exit(acceptanceCode)
