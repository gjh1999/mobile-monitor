#!/usr/bin/env node
/**
 * C3 · P3 R51 桌面交接界面黑盒验收。
 *
 * 运行真实 R51 Qt 主窗口、托盘、项目阻塞提示和审批弹窗的固定状态用例，
 * 并核对 `tests/smoke_desktop.py` 写出的 p3-result.json、场景与截图。
 *
 * 在仓库根目录执行：
 *   node refactor/tests/desktop/run_p3_desktop_acceptance.mjs --python <PySide6 Python>
 *
 * 未连接真实 A3/B3 服务、Codex 原生线程或实际回滚；这些由负责人统一联验。
 */

import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { copyFile, mkdir, readFile, rm, stat, writeFile } from 'node:fs/promises'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(here, '../../..')
const fixturePath = join(here, 'p3-fixtures.json')
const smokePath = join(repoRoot, 'tests/smoke_desktop.py')
const evidenceRoot = join(here, 'evidence')
const workRoot = join(repoRoot, '.local-evidence')

const REQUIRED_SCENARIOS = [
  'ide_blocking',
  'two_task_wait',
  'accept_once',
  'reject',
  'back_to_codex',
  'reconnect_dedupe',
  'original_thread_recovery',
]
const COMPONENTS = ['main_window', 'tray', 'blocking_prompt', 'approval_dialog']
const ASPECTS = ['material', 'interaction', 'animation', 'function']

function stamp() {
  const iso = new Date().toISOString().replace(/[-:]/g, '').replace(/\.\d+Z$/, 'Z')
  return `${iso}-${Math.random().toString(16).slice(2, 8)}`
}

function parseArgs(argv) {
  const options = {
    python: process.env.PYTHON || null,
    output: null,
    projectDirectory: null,
    keepWork: false,
  }
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index]
    if (arg === '--python') options.python = argv[++index]
    else if (arg === '--output') options.output = argv[++index]
    else if (arg === '--project-directory') options.projectDirectory = argv[++index]
    else if (arg === '--keep-work') options.keepWork = true
    else if (arg === '--help' || arg === '-h') {
      console.log(
        'usage: node run_p3_desktop_acceptance.mjs [--python <PySide6 python>] ' +
          '[--output <evidence dir>] [--project-directory <dir>] [--keep-work]',
      )
      process.exit(0)
    } else {
      throw new Error(`unknown argument: ${arg}`)
    }
  }
  return options
}

async function exists(path) {
  try {
    await stat(path)
    return true
  } catch {
    return false
  }
}

async function defaultPython() {
  const candidates = [
    process.env.PYTHON,
    join(repoRoot, '.venv/Scripts/python.exe'),
    join(repoRoot, '.v/Scripts/python.exe'),
    'python',
  ].filter(Boolean)
  for (const candidate of candidates) {
    if (candidate === 'python' || (await exists(candidate))) return candidate
  }
  return 'python'
}

function run(command, args, options = {}) {
  return new Promise((resolvePromise, rejectPromise) => {
    const started = Date.now()
    const child = spawn(command, args, {
      cwd: options.cwd || repoRoot,
      env: { ...process.env, ...options.env },
      stdio: ['ignore', 'pipe', 'pipe'],
      windowsHide: true,
    })
    let stdout = ''
    let stderr = ''
    child.stdout.on('data', (chunk) => {
      stdout += chunk
      if (options.echo) process.stdout.write(chunk)
    })
    child.stderr.on('data', (chunk) => {
      stderr += chunk
      if (options.echo) process.stderr.write(chunk)
    })
    child.on('error', rejectPromise)
    child.on('close', (code) =>
      resolvePromise({ code, stdout, stderr, elapsedMs: Date.now() - started }),
    )
  })
}

async function gitHead() {
  try {
    const result = await run('git', ['rev-parse', 'HEAD'])
    return result.code === 0 ? result.stdout.trim() : null
  } catch {
    return null
  }
}

async function sha256(path) {
  const data = await readFile(path)
  return createHash('sha256').update(data).digest('hex')
}

async function main() {
  const options = parseArgs(process.argv.slice(2))
  const python = options.python || (await defaultPython())
  const stampValue = stamp()
  const evidenceDir = resolve(options.output || join(evidenceRoot, `p3-${stampValue}`))
  const workDir = join(workRoot, `c3-p3-${stampValue}`)
  const p3ResultPath = join(workDir, 'p3-result.json')
  const fixture = JSON.parse(await readFile(fixturePath, 'utf8'))
  const baselineSha = await gitHead()
  const startedAt = new Date().toISOString()
  const started = Date.now()
  const failures = []
  let smoke = null
  let desktop = null

  await mkdir(evidenceDir, { recursive: true })
  await mkdir(workDir, { recursive: true })

  const smokeArgs = [smokePath, '--output', workDir]
  if (options.projectDirectory) {
    smokeArgs.push('--project-directory', resolve(options.projectDirectory))
  }

  try {
    smoke = await run(python, smokeArgs, { echo: true })
  } catch (error) {
    failures.push(`spawn ${python}: ${String(error)}`)
  }

  if (smoke) {
    if (smoke.code !== 0) {
      failures.push(`smoke_desktop.py exited ${smoke.code}`)
    }
    if (!(await exists(p3ResultPath))) {
      failures.push('p3-result.json was not written')
    } else {
      desktop = JSON.parse(await readFile(p3ResultPath, 'utf8'))
      if (desktop.result !== 'passed') failures.push(`desktop result=${desktop.result}`)
      if (desktop.error) failures.push(`desktop error: ${desktop.error}`)
    }
  }

  const checks = desktop?.checks || []
  const failedChecks = checks.filter((check) => !check.ok)
  if (failedChecks.length) failures.push(`${failedChecks.length} desktop checks failed`)

  const matrix = {}
  for (const component of COMPONENTS) {
    matrix[component] = {}
    for (const aspect of ASPECTS) {
      const rows = checks.filter(
        (check) => check.component === component && check.aspect === aspect && check.ok,
      )
      matrix[component][aspect] = rows.length
      if (!rows.length) failures.push(`missing component/aspect: ${component}/${aspect}`)
    }
  }

  const scenarios = desktop?.scenarios || {}
  for (const name of REQUIRED_SCENARIOS) {
    if (!scenarios[name]) failures.push(`missing scenario: ${name}`)
  }
  if (scenarios.accept_once && scenarios.accept_once.observed?.source_executions !== 1) {
    failures.push('accept_once did not execute exactly once at the source')
  }
  if (scenarios.reject && scenarios.reject.observed?.source_declines !== 1) {
    failures.push('reject did not produce exactly one source decline')
  }
  if (scenarios.reconnect_dedupe && scenarios.reconnect_dedupe.observed?.source_executions_after_done !== 1) {
    failures.push('reconnect_dedupe executed more than once')
  }
  if (scenarios.back_to_codex && scenarios.back_to_codex.observed?.target_decisions !== 0) {
    failures.push('back_to_codex submitted a target decision')
  }
  if (scenarios.original_thread_recovery && scenarios.original_thread_recovery.observed?.old_tool_replayed !== false) {
    failures.push('original_thread_recovery reported a replayed old tool')
  }
  if (scenarios.ide_blocking && scenarios.ide_blocking.observed?.handoff_enabled !== false) {
    failures.push('ide_blocking left handoff enabled')
  }
  if (scenarios.two_task_wait && scenarios.two_task_wait.observed?.send_enabled !== false) {
    failures.push('two_task_wait left send enabled')
  }

  const artifacts = []
  const copiedScreenshots = []
  if (desktop?.screenshots?.length) {
    for (const shot of desktop.screenshots) {
      const source = join(workDir, shot.path)
      if (!shot.saved || !(await exists(source))) {
        failures.push(`missing screenshot: ${shot.path}`)
        continue
      }
      const size = (await stat(source)).size
      if (size < 1024) failures.push(`screenshot too small: ${shot.path} (${size} bytes)`)
      const target = join(evidenceDir, shot.path)
      await copyFile(source, target)
      const hash = await sha256(target)
      copiedScreenshots.push({ name: shot.name, file: shot.path, bytes: size, sha256: hash })
    }
  } else {
    failures.push('no screenshots recorded')
  }

  if (desktop) {
    await copyFile(p3ResultPath, join(evidenceDir, 'p3-result.json'))
    artifacts.push({ file: 'p3-result.json', sha256: await sha256(join(evidenceDir, 'p3-result.json')) })
  }
  for (const shot of copiedScreenshots) {
    artifacts.push({ file: shot.file, sha256: shot.sha256 })
  }
  const fixtureSha = await sha256(fixturePath)
  artifacts.unshift({ file: 'p3-fixtures.json', sha256: fixtureSha })
  const pythonVersion =
    (await run(python, ['--version']).catch(() => null))?.stdout.trim() || null

  const result = {
    suite: 'C3 P3 R51 desktop acceptance',
    generated_at: new Date().toISOString(),
    started_at: startedAt,
    baseline_sha: baselineSha,
    candidate_branch: 'ticket/c3',
    fixture_id: fixture.fixture_id,
    fixture_sha256: fixtureSha,
    protocol_input: fixture.protocol_input,
    python,
    python_version: pythonVersion,
    smoke_exit_code: smoke?.code ?? null,
    smoke_elapsed_ms: smoke?.elapsedMs ?? null,
    desktop_result: desktop?.result ?? null,
    checks: checks.length,
    checks_passed: checks.filter((check) => check.ok).length,
    failed: failures.length,
    failures,
    components: matrix,
    scenarios,
    artifacts,
    unverified: [
      '真实 A3 Rust 源端清单与目标文件恢复',
      '真实 B3 Go 服务交接状态机与审批回执持久化',
      '真实 Codex 原生连接、原线程在 B 映射目录执行新一轮',
      '真实断网/重连、来源端审批执行与完整回滚',
    ],
  }
  await writeFile(join(evidenceDir, 'result.json'), `${JSON.stringify(result, null, 2)}\n`)
  await writeFile(
    join(evidenceDir, 'hashes.json'),
    `${JSON.stringify(artifacts, null, 2)}\n`,
  )
  const summary = [
    `C3 P3 R51 desktop acceptance — ${failures.length ? 'FAILED' : 'ALL PASSED'}`,
    `fixture ${fixture.fixture_id} protocol input ${fixture.protocol_input}`,
    `baseline ${baselineSha || 'unavailable'} branch ticket/c3`,
    `checks ${result.checks_passed}/${result.checks} passed, scenarios ${Object.keys(scenarios).length}, screenshots ${copiedScreenshots.length}`,
    `python ${python}`,
    '',
    ...REQUIRED_SCENARIOS.map(
      (name) => `${scenarios[name] ? 'PASS' : 'MISSING'} ${name}`,
    ),
    ...failures.map((failure) => `FAIL ${failure}`),
    '',
    'unverified: real A3/B3 services, native Codex thread recovery in the mapped directory,',
    'real reconnect/approval execution and the complete rollback are verified by the lead.',
  ]
  await writeFile(join(evidenceDir, 'summary.txt'), `${summary.join('\n')}\n`)

  if (!options.keepWork) {
    await rm(workDir, { recursive: true, force: true })
  }
  console.log(`\n${result.checks_passed}/${result.checks} checks, ${failures.length} failure(s)`)
  console.log(`evidence: ${evidenceDir}`)
  console.log(`elapsed: ${Date.now() - started} ms`)
  if (failures.length) {
    for (const failure of failures) console.error(`FAIL ${failure}`)
    process.exitCode = 1
  }
}

await main()
