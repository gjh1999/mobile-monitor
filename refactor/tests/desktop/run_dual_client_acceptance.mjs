#!/usr/bin/env node
/**
 * C1 参数化双客户端验收入口。
 *
 * 默认（夹具模式）：
 *   node refactor/tests/desktop/run_dual_client_acceptance.mjs
 * 使用内存协调服务与两个 ClientSession，覆盖保存、断线、重连、冲突、
 * 四档调度和手动合流，并记录哈希与耗时。
 *
 * 真实 A/B 模式（A1/B1 就绪后）：
 *   node refactor/tests/desktop/run_dual_client_acceptance.mjs \
 *     --agent-a http://127.0.0.1:7801 --agent-b http://127.0.0.1:7802 \
 *     --workspace workspace_W --branch main
 * 代理契约见 refactor/desktop/src/sync/agentClient.ts 与 README。
 */

import { copyFile, mkdir, readFile, stat, writeFile } from 'node:fs/promises'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  AgentClient,
  ClientSession,
  decideSchedule,
  sha256Hex,
} from '../../desktop/dist-lib/sync/index.js'
import { FixtureCoordinator } from './fixture-coordinator.mjs'
import { createFakeAgentPair } from './fake-agent.mjs'
import { runConversationScenarios } from './conversation-dual-client.mjs'
import {
  createLanxiSyncAgent,
  ensureGitProject,
  runProcess,
  sha256Hex as sha256BytesHex,
} from './lanxi_sync_agent.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(here, '../../..')
const fixturesPath = join(repoRoot, 'refactor/docs/protocol-draft/fixtures.json')
const fixtures = JSON.parse(await readFile(fixturesPath, 'utf8'))

function parseArgs(argv) {
  const args = {
    agentA: null,
    agentB: null,
    workspace: null,
    branch: null,
    work: null,
    evidence: null,
    selftestAgents: false,
    lanxiSync: null,
    serverUrl: null,
    deviceA: 'device_A',
    deviceB: 'device_B',
    tokenA: 'token-A',
    tokenB: 'token-B',
  }
  for (let index = 0; index < argv.length; index += 1) {
    const flag = argv[index]
    const value = argv[index + 1]
    switch (flag) {
      case '--agent-a':
        args.agentA = value
        index += 1
        break
      case '--agent-b':
        args.agentB = value
        index += 1
        break
      case '--workspace':
        args.workspace = value
        index += 1
        break
      case '--branch':
        args.branch = value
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
      case '--selftest-agents':
        args.selftestAgents = true
        break
      case '--lanxi-sync':
        args.lanxiSync = value
        index += 1
        break
      case '--server-url':
        args.serverUrl = value
        index += 1
        break
      case '--device-a':
        args.deviceA = value
        index += 1
        break
      case '--device-b':
        args.deviceB = value
        index += 1
        break
      case '--token-a':
        args.tokenA = value
        index += 1
        break
      case '--token-b':
        args.tokenB = value
        index += 1
        break
      case '--help':
        printHelp()
        process.exit(0)
        break
      default:
        if (flag === '--') break
        throw new Error(`unknown argument: ${flag}`)
    }
  }
  return args
}

function printHelp() {
  console.log(`C1 双客户端验收
  默认夹具模式: node run_dual_client_acceptance.mjs
  真实 A/B 模式: node run_dual_client_acceptance.mjs --agent-a URL --agent-b URL [--workspace W] [--branch main]
  真实 CLI 模式: node run_dual_client_acceptance.mjs --lanxi-sync <exe> --server-url <Go 服务地址> [--device-a ID --device-b ID --token-a T --token-b T] [--workspace W] [--branch main]
  代理契约自测: node run_dual_client_acceptance.mjs --selftest-agents（本地假代理，不代表真实联调）
  可选: --work DIR（完整日志）, --evidence DIR（交付证据）`)
}

function stamp() {
  const iso = new Date().toISOString().replace(/[-:]/g, '').replace(/\.\d+Z$/, 'Z')
  return `${iso}-${Math.random().toString(16).slice(2, 8)}`
}

function round(value) {
  return Math.round(value * 100) / 100
}

function same(actual, expected) {
  return JSON.stringify(actual) === JSON.stringify(expected)
}

function createContext(name, timeline) {
  const started = performance.now()
  const assertions = []
  const metrics = {}
  const record = (label, expected, actual) => {
    const ok = same(actual, expected)
    assertions.push({ label, ok, expected, actual })
    if (!ok) {
      throw new Error(
        `${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`,
      )
    }
  }
  const recordTrue = (label, value) => record(label, true, Boolean(value))
  const note = (event, detail) => timeline.push({ scenario: name, event, detail })
  return { name, assertions, metrics, record, recordTrue, note, started }
}

async function runScenario(name, timeline, fn) {
  const context = createContext(name, timeline)
  let error = null
  try {
    await fn(context)
  } catch (caught) {
    error = String(caught?.stack ?? caught)
  }
  const scenario = {
    name,
    ok: error === null,
    elapsed_ms: round(performance.now() - context.started),
    assertions: context.assertions,
    metrics: context.metrics,
    ...(error ? { error } : {}),
  }
  if (error) console.error(`[FAIL] ${name}: ${error.split('\n')[0]}`)
  else console.log(`[PASS] ${name} (${scenario.elapsed_ms} ms)`)
  return scenario
}

/* ------------------------------------------------------------------ */
/* 夹具模式                                                            */
/* ------------------------------------------------------------------ */

async function runFixtureScenarios() {
  const scenarios = []
  const timeline = []
  const workspaceId = fixtures.workspace.workspace_id
  const branch = fixtures.workspace.branch
  const clock = { value: fixtures.timeline.t0 + 10 }
  const now = () => clock.value
  const coordinator = new FixtureCoordinator(fixtures, { now })
  const a = new ClientSession({
    deviceId: 'device_A',
    workspaceId,
    branch,
    transport: coordinator.transportFor('device_A'),
    policy: 'high',
    now,
    operationPrefix: 'opA',
  })
  const b = new ClientSession({
    deviceId: 'device_B',
    workspaceId,
    branch,
    transport: coordinator.transportFor('device_B'),
    policy: 'high',
    now,
    operationPrefix: 'opB',
  })
  const initialFiles = {
    p: { text: fixtures.contents.v7.text, sha256: fixtures.contents.v7.sha256 },
  }
  const initialApplied = {
    p: { version: 7, sha256: fixtures.contents.v7.sha256, deleted: false },
  }
  await a.initialize({
    cursor: fixtures.initial.b_last_ack_seq,
    headSeq: fixtures.initial.head_seq,
    files: initialFiles,
    applied: initialApplied,
    lease: { ...fixtures.initial.lease },
  })
  await b.initialize({
    cursor: fixtures.initial.b_last_ack_seq,
    headSeq: fixtures.initial.head_seq,
    files: initialFiles,
    applied: initialApplied,
    lease: null,
  })

  scenarios.push(
    await runScenario('save-a-to-b', timeline, async (ctx) => {
      const started = performance.now()
      ctx.note('A.save', 'p <- v8')
      const saved = await a.saveFile('p', fixtures.contents.v8.text)
      ctx.record('A auto-flushed', true, saved.flushed)
      ctx.record('A cursor after save', 41, a.cursor)
      ctx.record('A head after save', 41, a.headSeq)
      const receipt = coordinator.receipts.get(saved.operationId).receipt
      ctx.record(
        'request digest equals receipt digest',
        receipt.request_digest,
        a.getOperationDigest(saved.operationId),
      )
      const pullStarted = performance.now()
      ctx.note('B.pull', `after_seq=40`)
      const pull = await b.pullAndApply()
      ctx.record('B applied', 1, pull.applied)
      ctx.record('B cursor', 41, b.cursor)
      ctx.record('B p sha256', fixtures.contents.v8.sha256, b.getLocalFile('p')?.sha256)
      ctx.record('B content equals v8', true, b.getLocalFile('p')?.text === fixtures.contents.v8.text)
      ctx.metrics.end_to_end_ms = round(performance.now() - started)
      ctx.metrics.b_pull_ms = round(performance.now() - pullStarted)
      ctx.recordTrue('fixture end-to-end under 5s', ctx.metrics.end_to_end_ms < 5000)
      ctx.note('B.ack', `seq=${b.cursor}`)
    }),
  )

  scenarios.push(
    await runScenario('disconnect-and-reconnect', timeline, async (ctx) => {
      b.disconnect()
      ctx.record('B offline phase', 'offline', b.snapshot().phase)
      clock.value += 1
      ctx.note('A.save', 'p <- v9 while B offline')
      await a.saveFile('p', fixtures.contents.v9.text)
      ctx.record('A cursor after offline save', 42, a.cursor)
      const offlinePull = await b.pullAndApply()
      ctx.record('B offline pull status', 'offline', offlinePull.status)
      ctx.record('B cursor unchanged', 41, b.cursor)
      ctx.record('B p sha256 unchanged', fixtures.contents.v8.sha256, b.getLocalFile('p')?.sha256)
      ctx.metrics.outage_seconds = 1
      const reconnectStarted = performance.now()
      ctx.note('B.reconnect', 'pull after_seq=41')
      const reconnected = await b.reconnect()
      ctx.record('B reconnect applied', 1, reconnected.applied)
      ctx.record('B cursor after reconnect', 42, b.cursor)
      ctx.record('B p sha256 after reconnect', fixtures.contents.v9.sha256, b.getLocalFile('p')?.sha256)
      ctx.metrics.reconnect_to_applied_ms = round(performance.now() - reconnectStarted)
      ctx.recordTrue('reconnect applied under 5s', ctx.metrics.reconnect_to_applied_ms < 5000)
    }),
  )

  scenarios.push(
    await runScenario('conflict-both-sides-and-resolution', timeline, async (ctx) => {
      b.disconnect()
      clock.value += 1
      ctx.note('B.save', 'p <- stale while offline')
      await b.saveFile('p', fixtures.contents.stale.text)
      ctx.record('B local edit queued', 1, b.snapshot().pending.length)
      ctx.note('A.save', 'p <- v10 while B offline')
      await a.saveFile('p', fixtures.contents.v10.text)
      ctx.record('A cursor after v10', 43, a.cursor)
      ctx.note('B.reconnect', 'detect dirty local file')
      const reconnected = await b.reconnect()
      ctx.record('B new conflicts', 1, reconnected.conflicts)
      const state = b.snapshot()
      ctx.record('B phase', 'conflict', state.phase)
      const conflict = state.conflicts[0]
      ctx.record('conflict local sha256', fixtures.contents.stale.sha256, conflict.local.sha256)
      ctx.record('conflict remote sha256', fixtures.contents.v10.sha256, conflict.remote.sha256)
      ctx.record('conflict copy path', 'p.conflict-device_B', conflict.copyPath)
      ctx.record(
        'local bytes preserved in conflict side',
        true,
        conflict.local.text === fixtures.contents.stale.text,
      )
      ctx.record('remote applied to path', fixtures.contents.v10.sha256, b.getLocalFile('p')?.sha256)
      ctx.record('conflict persisted then cursor advanced', 43, b.cursor)
      ctx.recordTrue('no silent overwrite', conflict.local.sha256 !== conflict.remote.sha256)

      clock.value = fixtures.timeline.t0 + 31
      const lease = await b.acquireLease()
      ctx.record('B lease fencing token', 18, lease.fencing_token)
      ctx.note('B.resolve', 'keep-local rebased on v10')
      const resolved = await b.resolveConflict(conflict.conflictId, 'keep-local')
      ctx.record('conflict status', 'resolved', resolved.conflict.status)
      ctx.record('resolution base version', 10, resolved.operation?.baseVersion)
      ctx.record('B cursor after resolution', 44, b.cursor)
      ctx.record('B p sha256 after resolution', fixtures.contents.stale.sha256, b.getLocalFile('p')?.sha256)
      const pullA = await a.pullAndApply()
      ctx.record('A applied resolution event', 1, pullA.applied)
      ctx.record('A p sha256 after resolution', fixtures.contents.stale.sha256, a.getLocalFile('p')?.sha256)
    }),
  )

  scenarios.push(
    await runScenario('four-tier-scheduling', timeline, async (ctx) => {
      const at = fixtures.timeline.t0 + 100
      const base = { now: at, hasPending: true, online: true }
      const decisions = {}
      for (const policy of ['high', '12h', '24h', 'on-enter']) {
        const decision = decideSchedule({
          ...base,
          policy,
          lastSuccessAt: at - 60,
          enteredAt: policy === 'on-enter' ? at - 6000 : null,
        })
        decisions[policy] = {
          immediate: decision.immediate,
          dueAt: decision.dueAt,
          reason: decision.reason,
        }
        ctx.note('schedule', `${policy}: ${decision.detail}`)
      }
      ctx.record('high immediate', true, decisions.high.immediate)
      ctx.record('12h waiting', false, decisions['12h'].immediate)
      ctx.record('12h dueAt', at - 60 + 12 * 3600 * 1000, decisions['12h'].dueAt)
      ctx.record('24h waiting', false, decisions['24h'].immediate)
      ctx.record('24h dueAt', at - 60 + 24 * 3600 * 1000, decisions['24h'].dueAt)
      ctx.record('on-enter immediate after 5s', true, decisions['on-enter'].immediate)
      const manual = decideSchedule({
        ...base,
        policy: '24h',
        lastSuccessAt: at,
        manualRequestedAt: at - 1,
      })
      ctx.record('manual merge immediate', true, manual.immediate)
      ctx.record('manual merge reason', 'manual', manual.reason)
      const blocked = decideSchedule({
        ...base,
        policy: 'high',
        branchBlocked: '不是登记分支',
        manualRequestedAt: at,
      })
      ctx.record('branch block wins', false, blocked.immediate)
      ctx.record('branch block reason', 'blocked', blocked.reason)
      ctx.metrics.policies = decisions
    }),
  )

  scenarios.push(
    await runScenario('manual-merge-flush', timeline, async (ctx) => {
      b.setPolicy('24h')
      clock.value += 1
      ctx.note('B.save', 'p <- alt under 24h policy')
      await b.saveFile('p', fixtures.contents.alt.text)
      const waitingState = b.snapshot()
      ctx.record('B pending after save', 1, waitingState.pending.length)
      ctx.record('B phase while waiting', 'waiting', waitingState.phase)
      ctx.record('B wait reason', 'schedule', waitingState.waitReason)
      ctx.record('B did not auto-flush', 44, b.cursor)
      b.requestManualMerge()
      const manualStarted = performance.now()
      ctx.note('B.manual-merge', 'force flush')
      const flush = await b.flushPending()
      ctx.record('manual flush status', 'flushed', flush.status)
      ctx.record('B cursor after manual merge', 45, b.cursor)
      ctx.metrics.manual_request_to_flush_ms = round(performance.now() - manualStarted)
      const pullA = await a.pullAndApply()
      ctx.record('A applied manual merge', 1, pullA.applied)
      ctx.record('A p sha256 after manual merge', fixtures.contents.alt.sha256, a.getLocalFile('p')?.sha256)
      ctx.recordTrue(
        'manual merge under 5s in fixture mode',
        ctx.metrics.manual_request_to_flush_ms < 5000,
      )
    }),
  )

  const conversation = await runConversationScenarios({ runScenario, timeline })
  scenarios.push(...conversation.scenarios)

  const finalHashes = {
    a_p: a.getLocalFile('p')?.sha256 ?? null,
    b_p: b.getLocalFile('p')?.sha256 ?? null,
    coordinator_head: coordinator.headSeq,
    coordinator_events: coordinator.eventCount(),
    a_cursor: a.cursor,
    b_cursor: b.cursor,
    conversation_last_scenario: conversation.finalHashes.conversation_last_scenario,
  }
  return {
    mode: 'fixtures',
    scenarios,
    timeline,
    finalHashes,
    realIntegration:
      'file sync: pending A1 (Rust local core) and B1 (Go coordinator); conversation sync: pending A2 (Rust outbox) and B2 (Go conversation API) not delivered to this copy',
    coordinator,
  }
}

/* ------------------------------------------------------------------ */
/* 真实 A/B 代理模式                                                   */
/* ------------------------------------------------------------------ */

async function runAgentScenarios(agentA, agentB, options, hooks = {}) {
  const scenarios = []
  const timeline = []
  const workspaceId = options.workspace ?? fixtures.workspace.workspace_id
  const branch = options.branch ?? fixtures.workspace.branch

  scenarios.push(
    await runScenario('agent-preflight', timeline, async (ctx) => {
      const stateA = await agentA.getState()
      const stateB = await agentB.getState()
      ctx.record('A workspace', workspaceId, stateA.workspace_id)
      ctx.record('B workspace', workspaceId, stateB.workspace_id)
      ctx.record('A branch', branch, stateA.branch)
      ctx.record('B branch', branch, stateB.branch)
      ctx.recordTrue('A and B are different devices', stateA.device_id !== stateB.device_id)
      ctx.metrics.device_a = stateA.device_id
      ctx.metrics.device_b = stateB.device_id
      ctx.metrics.project_a = stateA.project_dir
      ctx.metrics.project_b = stateB.project_dir
      ctx.note('preflight', `${stateA.device_id}@${stateA.project_dir} / ${stateB.device_id}@${stateB.project_dir}`)
    }),
  )

  scenarios.push(
    await runScenario('agent-save-a-to-b', timeline, async (ctx) => {
      const started = performance.now()
      ctx.note('A.write', 'p <- v8')
      await agentA.writeFile('p', fixtures.contents.v8.text)
      await agentA.sync()
      ctx.note('B.sync', 'pull after A commit')
      await agentB.sync()
      const file = await agentB.readFile('p')
      ctx.record('B p sha256', fixtures.contents.v8.sha256, file.sha256)
      ctx.metrics.end_to_end_ms = round(performance.now() - started)
      ctx.recordTrue('end-to-end measured', ctx.metrics.end_to_end_ms >= 0)
    }),
  )

  scenarios.push(
    await runScenario('agent-disconnect-reconnect', timeline, async (ctx) => {
      ctx.note('B.disconnect', 'simulate offline')
      await agentB.disconnect()
      const offline = await agentB.getState()
      ctx.record('B offline', true, Boolean(offline.offline))
      ctx.note('A.write', 'p <- v9 while B offline')
      await agentA.writeFile('p', fixtures.contents.v9.text)
      await agentA.sync()
      const beforeReconnect = await agentB.readFile('p')
      ctx.record('B unchanged while offline', fixtures.contents.v8.sha256, beforeReconnect.sha256)
      const reconnectStarted = performance.now()
      const reconnected = await agentB.reconnect()
      const afterReconnect = await agentB.readFile('p')
      ctx.record('B p sha256 after reconnect', fixtures.contents.v9.sha256, afterReconnect.sha256)
      ctx.metrics.reconnect_applied = reconnected.applied
      ctx.metrics.reconnect_ms = round(performance.now() - reconnectStarted)
    }),
  )

  scenarios.push(
    await runScenario('agent-conflict-both-sides', timeline, async (ctx) => {
      ctx.note('B.disconnect', 'offline edit begins')
      await agentB.disconnect()
      await agentB.writeFile('p', fixtures.contents.stale.text)
      ctx.note('A.write', 'p <- v10 while B offline')
      await agentA.writeFile('p', fixtures.contents.v10.text)
      await agentA.sync()
      ctx.note('B.reconnect', 'detect conflict')
      await agentB.reconnect()
      const state = await agentB.getState()
      ctx.recordTrue('B reports conflict', state.conflicts.length > 0)
      const conflict = state.conflicts.find((entry) => entry.path === 'p') ?? state.conflicts[0]
      ctx.recordTrue('conflict has id', Boolean(conflict?.conflict_id))
      const file = await agentB.readFile('p')
      ctx.record('remote applied to path', fixtures.contents.v10.sha256, file.sha256)
      await hooks.beforeResolve?.()
      ctx.note('B.lease', 'acquire write access for resolution')
      await agentB.acquireLease()
      ctx.note('B.resolve', 'keep-local rebased on latest remote')
      await agentB.resolve(conflict.conflict_id, 'keep-local')
      await agentA.sync()
      const fileA = await agentA.readFile('p')
      ctx.record('A received resolved local content', fixtures.contents.stale.sha256, fileA.sha256)
      ctx.metrics.conflict_id = conflict.conflict_id
    }),
  )

  scenarios.push(
    await runScenario('agent-four-tier-and-manual-merge', timeline, async (ctx) => {
      ctx.note('B.schedule', 'switch to 24h')
      await agentB.setPolicy('24h')
      ctx.note('B.write', 'p <- alt, should wait')
      await agentB.writeFile('p', fixtures.contents.alt.text)
      await agentB.sync()
      const beforeManual = await agentA.readFile('p')
      ctx.record('24h policy does not upload early', fixtures.contents.stale.sha256, beforeManual.sha256)
      const manualStarted = performance.now()
      ctx.note('B.manual-merge', 'force transfer')
      const merged = await agentB.manualMerge()
      await agentA.sync()
      const afterManual = await agentA.readFile('p')
      ctx.record('manual merge uploads alt', fixtures.contents.alt.sha256, afterManual.sha256)
      ctx.metrics.manual_merge_ms = round(performance.now() - manualStarted)
      ctx.metrics.manual_merge_applied = merged.applied
      const longDue = decideSchedule({
        policy: '24h',
        now: fixtures.timeline.t0,
        hasPending: true,
        online: true,
        lastSuccessAt: fixtures.timeline.t0 - 60,
      })
      ctx.record('12/24h schedule is not due early', false, longDue.immediate)
    }),
  )

  return {
    mode: 'agents',
    scenarios,
    timeline,
    finalHashes: {},
    realIntegration: 'agents provided',
  }
}

/* ------------------------------------------------------------------ */
/* 真实 lanxi-sync CLI 模式                                            */
/* ------------------------------------------------------------------ */

async function serverRequest(serverUrl, path, token) {
  const response = await fetch(`${serverUrl}${path}`, {
    headers: { Authorization: `Bearer ${token}`, Accept: 'application/json' },
  })
  const text = await response.text()
  if (!response.ok) {
    throw new Error(`服务请求 ${path} 返回 HTTP ${response.status}: ${text.slice(0, 300)}`)
  }
  return JSON.parse(text)
}

async function recordGitBranch(context, projectDir, branch, label) {
  const result = await runProcess('git', ['rev-parse', '--abbrev-ref', 'HEAD'], {
    cwd: projectDir,
  })
  context.record(`${label} git exit`, 0, result.code)
  context.record(`${label} git branch`, branch, result.stdout.trim())
}

async function hashFile(path) {
  return sha256BytesHex(await readFile(path))
}

function textContent(text) {
  const bytes = Buffer.from(text, 'utf8')
  return { text, sha256: sha256BytesHex(bytes), size: bytes.length }
}

async function pathExists(path) {
  return stat(path).then(
    () => true,
    () => false,
  )
}

async function conflictCopySha256(projectDir, relative) {
  if (!relative) return null
  return sha256BytesHex(await readFile(join(projectDir, '.lanxi-sync', relative)))
}

/**
 * 同一路径可能同时存在“上传被拒”和“事件应用分叉”两条冲突记录。
 * 逐条用真实 CLI 解决，返回最后一条的 resolve+sync 结果供场景断言。
 */
async function resolveAllForPath(agent, relative, action, mergedText) {
  const listed = await agent.listConflicts()
  const conflicts = listed.conflicts.filter((conflict) => conflict.path === relative)
  const results = []
  for (const conflict of conflicts) {
    results.push(await agent.resolveConflict(String(conflict.id), action, mergedText))
  }
  return {
    listed,
    conflicts,
    results,
    last: results.length > 0 ? results[results.length - 1] : null,
  }
}

async function runRealCliScenarios(args, workDir, evidenceDir) {
  const workspaceId = args.workspace ?? fixtures.workspace.workspace_id
  const branch = args.branch ?? 'main'
  const serverUrl = args.serverUrl.replace(/\/+$/, '')
  const scenarios = []
  const timeline = []
  const projectsRoot = join(workDir, 'projects')
  const projectA = join(projectsRoot, 'device_A')
  const projectB = join(projectsRoot, 'device_B')
  await ensureGitProject(projectA, branch)
  await ensureGitProject(projectB, branch)
  const logDirA = join(workDir, 'agents', 'device_A')
  const logDirB = join(workDir, 'agents', 'device_B')
  await mkdir(logDirA, { recursive: true })
  await mkdir(logDirB, { recursive: true })

  const agentA = await createLanxiSyncAgent({
    cliPath: args.lanxiSync,
    projectDir: projectA,
    deviceId: args.deviceA,
    token: args.tokenA,
    upstreamUrl: serverUrl,
    workspaceId,
    branch,
    logDir: logDirA,
  })
  const agentB = await createLanxiSyncAgent({
    cliPath: args.lanxiSync,
    projectDir: projectB,
    deviceId: args.deviceB,
    token: args.tokenB,
    upstreamUrl: serverUrl,
    workspaceId,
    branch,
    logDir: logDirB,
  })
  const capabilities = agentA.capabilities()
  const pendingUpstream = capabilities.unsupported.map((entry) => ({
    ...entry,
    status: 'pending_upstream_interface',
  }))

  let finalHashes = {}
  let realCli = null
  try {
    scenarios.push(
      await runScenario('real-cli-preflight', timeline, async (ctx) => {
        const stateA = await agentA.getState()
        const stateB = await agentB.getState()
        ctx.record('A device', args.deviceA, stateA.device_id)
        ctx.record('B device', args.deviceB, stateB.device_id)
        ctx.record('A workspace', workspaceId, stateA.workspace_id)
        ctx.record('B workspace', workspaceId, stateB.workspace_id)
        ctx.record('A branch', branch, stateA.branch)
        ctx.record('B branch', branch, stateB.branch)
        ctx.recordTrue(
          'A/B use different project dirs',
          stateA.project_dir !== stateB.project_dir,
        )
        ctx.recordTrue(
          'A SQLite state exists',
          await stat(join(projectA, '.lanxi-sync', 'state.sqlite3')).then(
            () => true,
            () => false,
          ),
        )
        ctx.recordTrue(
          'B SQLite state exists',
          await stat(join(projectB, '.lanxi-sync', 'state.sqlite3')).then(
            () => true,
            () => false,
          ),
        )
        ctx.recordTrue('A status opened SQLite', Boolean(stateA.sqlite_version))
        ctx.recordTrue('B status opened SQLite', Boolean(stateB.sqlite_version))
        await recordGitBranch(ctx, projectA, branch, 'A')
        await recordGitBranch(ctx, projectB, branch, 'B')
        const health = await serverRequest(serverUrl, '/healthz', args.tokenA)
        ctx.record('real service health', 'ready', health.status)
        ctx.record('capabilities unsupported count', 0, capabilities.unsupported.length)
        for (const operation of [
          'POST /schedule',
          'POST /enter',
          'POST /manual-merge',
          'GET /conflicts',
          'POST /lease/acquire',
          'POST /lease/renew',
          'POST /lease/release',
          'POST /lease/status',
          'POST /resolve',
        ]) {
          ctx.recordTrue(
            `capability supported ${operation}`,
            capabilities.supported.includes(operation),
          )
        }
        for (const command of ['config', 'enter', 'lease', 'conflict', 'merge']) {
          ctx.recordTrue(
            `CLI help advertises ${command}`,
            capabilities.cli.help.includes(`${command}`),
          )
        }
        const baselineA = await agentA.sync()
        const baselineB = await agentB.sync()
        ctx.record('A baseline sync exit', 0, baselineA.exit_code)
        ctx.record('B baseline sync exit', 0, baselineB.exit_code)
        ctx.record('A baseline cursor', 0, baselineA.cursor)
        ctx.record('B baseline cursor', 0, baselineB.cursor)
        ctx.metrics.device_a = stateA.device_id
        ctx.metrics.device_b = stateB.device_id
        ctx.metrics.project_a = stateA.project_dir
        ctx.metrics.project_b = stateB.project_dir
        ctx.metrics.cli_sha256 = capabilities.cli.sha256
        ctx.metrics.proxy_a = agentA.proxyUrl
        ctx.metrics.proxy_b = agentB.proxyUrl
        ctx.note(
          'preflight',
          `${stateA.device_id}@${stateA.project_dir} / ${stateB.device_id}@${stateB.project_dir} → ${serverUrl}`,
        )
      }),
    )

    const v8 = fixtures.contents.v8
    const v9 = fixtures.contents.v9
    const v10 = fixtures.contents.v10
    const stale = fixtures.contents.stale
    const alt = fixtures.contents.alt

    scenarios.push(
      await runScenario('real-cli-save-a-to-b', timeline, async (ctx) => {
        const started = performance.now()
        ctx.note('A.write', 'p <- v8')
        const written = await agentA.writeFile('p', v8.text)
        ctx.record('A written sha256', v8.sha256, written.sha256)
        const syncA = await agentA.sync()
        ctx.record('A sync exit', 0, syncA.exit_code)
        ctx.record('A uploads committed', 1, syncA.report.uploads_committed)
        ctx.record('A cursor', 1, syncA.cursor)
        ctx.note('B.sync', 'pull after A commit')
        const syncB = await agentB.sync()
        ctx.record('B sync exit', 0, syncB.exit_code)
        ctx.record('B applied', 1, syncB.applied)
        ctx.record('B cursor', 1, syncB.cursor)
        const fileB = await agentB.readFile('p')
        ctx.record('B p sha256', v8.sha256, fileB.sha256)
        ctx.record('B p content', v8.text, fileB.text)
        ctx.metrics.end_to_end_ms = round(performance.now() - started)
        ctx.recordTrue('real CLI end-to-end measured', ctx.metrics.end_to_end_ms >= 0)
        ctx.note('B.ack', 'seq=1')
      }),
    )

    scenarios.push(
      await runScenario('real-cli-disconnect-reconnect', timeline, async (ctx) => {
        const offlineState = await agentB.disconnect()
        ctx.record('B offline phase', 'offline', offlineState.phase)
        ctx.record('B offline flag', true, offlineState.offline)
        ctx.note('A.write', 'p <- v9 while B offline')
        await agentA.writeFile('p', v9.text)
        const syncA = await agentA.sync()
        ctx.record('A v9 sync exit', 0, syncA.exit_code)
        ctx.record('A cursor', 2, syncA.cursor)
        const whileOffline = await agentB.readFile('p')
        ctx.record('B p unchanged while offline', v8.sha256, whileOffline.sha256)
        const offlineSync = await agentB.sync()
        ctx.record('B offline sync exit', 3, offlineSync.exit_code)
        ctx.recordTrue(
          'B offline sync reported errors',
          Array.isArray(offlineSync.report.errors) && offlineSync.report.errors.length > 0,
        )
        ctx.record('B cursor unchanged while offline', 1, offlineSync.cursor)
        const reconnectStarted = performance.now()
        ctx.note('B.reconnect', 'pull after_seq=1')
        const reconnected = await agentB.reconnect()
        ctx.record('B reconnect exit', 0, reconnected.exit_code)
        ctx.record('B reconnect applied', 1, reconnected.applied)
        ctx.record('B cursor after reconnect', 2, reconnected.cursor)
        const afterReconnect = await agentB.readFile('p')
        ctx.record('B p sha after reconnect', v9.sha256, afterReconnect.sha256)
        ctx.metrics.reconnect_ms = round(performance.now() - reconnectStarted)
        ctx.recordTrue('reconnect applied measured', ctx.metrics.reconnect_ms >= 0)
      }),
    )

    scenarios.push(
      await runScenario('real-cli-conflict-both-sides', timeline, async (ctx) => {
        await agentB.disconnect()
        ctx.note('B.write', 'p <- stale while offline')
        await agentB.writeFile('p', stale.text)
        ctx.note('A.write', 'p <- v10 while B offline')
        await agentA.writeFile('p', v10.text)
        const syncA = await agentA.sync()
        ctx.record('A v10 sync exit', 0, syncA.exit_code)
        ctx.record('A cursor', 3, syncA.cursor)
        const offlineSync = await agentB.sync()
        ctx.record('B offline sync exit', 3, offlineSync.exit_code)
        ctx.recordTrue('B queued local edit while offline', offlineSync.report.scanned >= 1)
        ctx.note('B.reconnect', 'detect conflict')
        const reconnected = await agentB.reconnect()
        ctx.record('B reconnect exit', 0, reconnected.exit_code)
        ctx.recordTrue('B reports new conflicts', reconnected.conflicts >= 1)
        const stateB = await agentB.getState()
        ctx.record('B cursor after conflict', 3, stateB.cursor)
        ctx.record('B last ack', 3, stateB.last_ack)
        const conflict = stateB.conflicts.find((entry) => entry.path === 'p')
        ctx.recordTrue('B has conflict for p', Boolean(conflict))
        ctx.record('conflict local sha256', stale.sha256, conflict.local_sha256)
        ctx.record('conflict remote sha256', v10.sha256, conflict.remote_sha256)
        ctx.record('conflict status', 'open', conflict.status)
        ctx.recordTrue(
          'conflict sides differ',
          conflict.local_sha256 !== conflict.remote_sha256,
        )
        const localCopy = await readFile(join(projectB, '.lanxi-sync', conflict.local_copy))
        ctx.record('local conflict copy sha256', stale.sha256, sha256BytesHex(localCopy))
        const remoteCopy = await readFile(join(projectB, '.lanxi-sync', conflict.remote_copy))
        ctx.record('remote conflict copy sha256', v10.sha256, sha256BytesHex(remoteCopy))
        const bFile = await agentB.readFile('p')
        ctx.record('B main path not silently overwritten', stale.sha256, bFile.sha256)
        const aFile = await agentA.readFile('p')
        ctx.record('A p sha256', v10.sha256, aFile.sha256)
        const pendingP = stateB.pending.find((entry) => entry.path === 'p')
        ctx.record('B pending p status', 'conflict', pendingP?.status)
        ctx.metrics.conflict_id = conflict.conflict_id
        ctx.metrics.conflict_local_copy = conflict.local_copy
        ctx.metrics.conflict_remote_copy = conflict.remote_copy
      }),
    )

    scenarios.push(
      await runScenario('real-cli-manual-merge-sync', timeline, async (ctx) => {
        ctx.note('B.write', 'q <- alt, manual sync')
        await agentB.writeFile('q', alt.text)
        const manual = await agentB.manualMerge()
        ctx.record('manual merge command', 'merge', manual.command)
        ctx.record('manual merge report flag', true, manual.manual)
        ctx.record('manual merge exit', 0, manual.exit_code)
        ctx.record('manual merge uploads committed', 1, manual.submitted)
        ctx.record('manual merge cursor', 4, manual.cursor)
        const syncA = await agentA.sync()
        ctx.record('A sync exit', 0, syncA.exit_code)
        ctx.record('A applied q event', 1, syncA.applied)
        ctx.record('A cursor', 4, syncA.cursor)
        const fileA = await agentA.readFile('q')
        ctx.record('A q sha256', alt.sha256, fileA.sha256)
        ctx.metrics.manual_request_to_flush_ms = manual.elapsed_ms
      }),
    )

    scenarios.push(
      await runScenario('real-cli-interfaces-supported', timeline, async (ctx) => {
        ctx.record('capabilities unsupported count', 0, capabilities.unsupported.length)
        for (const operation of [
          'POST /schedule',
          'POST /enter',
          'POST /manual-merge',
          'GET /conflicts',
          'POST /lease/acquire',
          'POST /lease/renew',
          'POST /lease/release',
          'POST /lease/status',
          'POST /resolve',
        ]) {
          ctx.recordTrue(
            `supported ${operation}`,
            capabilities.supported.includes(operation),
          )
        }
        const leaseStatus = await agentA.lease('status')
        ctx.record('lease status CLI exit', 0, leaseStatus.exit_code)
        ctx.recordTrue('lease status returns CLI payload', Boolean(leaseStatus.payload))
        const conflicts = await agentB.listConflicts()
        ctx.record('conflict list CLI exit', 0, conflicts.exit_code)
        ctx.recordTrue('conflict list returns array', Array.isArray(conflicts.conflicts))
        ctx.recordTrue(
          'conflict list reports p',
          conflicts.conflicts.some((conflict) => conflict.path === 'p'),
        )
        ctx.note(
          'interfaces',
          `lease status exit ${leaseStatus.exit_code}; conflict list exit ${conflicts.exit_code}`,
        )
      }),
    )

    scenarios.push(
      await runScenario('real-cli-server-state', timeline, async (ctx) => {
        const manifest = await serverRequest(
          serverUrl,
          `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/manifest`,
          args.tokenA,
        )
        ctx.record('manifest workspace', workspaceId, manifest.workspace_id)
        ctx.record('manifest branch', branch, manifest.branch)
        const pEntry = manifest.entries.find((entry) => entry.path === 'p')
        const qEntry = manifest.entries.find((entry) => entry.path === 'q')
        ctx.record('server p version', 3, pEntry?.version)
        ctx.record('server p sha256', v10.sha256, pEntry?.sha256)
        ctx.record('server q version', 1, qEntry?.version)
        ctx.record('server q sha256', alt.sha256, qEntry?.sha256)
        const events = await serverRequest(
          serverUrl,
          `/api/v1/workspaces/${encodeURIComponent(workspaceId)}/events?stream=files&after_seq=0&limit=100`,
          args.tokenA,
        )
        ctx.record(
          'server event seqs',
          JSON.stringify([1, 2, 3, 4]),
          JSON.stringify(events.events.map((event) => event.seq)),
        )
        ctx.recordTrue(
          'event ids are opaque non-empty strings',
          events.events.every(
            (event) => typeof event.event_id === 'string' && event.event_id.length > 0,
          ),
        )
        const stateA = await agentA.getState()
        const stateB = await agentB.getState()
        ctx.record('A cursor', 4, stateA.cursor)
        ctx.record('B cursor', 4, stateB.cursor)
        ctx.record('A last ack', 4, stateA.last_ack)
        ctx.record('B last ack', 4, stateB.last_ack)
        const baselineP = stateB.baselines.find((entry) => entry.path === 'p')
        const baselineQ = stateB.baselines.find((entry) => entry.path === 'q')
        ctx.record('B baseline p version', 3, baselineP?.version)
        ctx.record('B baseline p sha256', v10.sha256, baselineP?.sha256)
        ctx.record('B baseline q version', 1, baselineQ?.version)
        ctx.record('B baseline q sha256', alt.sha256, baselineQ?.sha256)
        const sqliteA = join(projectA, '.lanxi-sync', 'state.sqlite3')
        const sqliteB = join(projectB, '.lanxi-sync', 'state.sqlite3')
        finalHashes = {
          a_p: (await agentA.readFile('p')).sha256,
          a_q: (await agentA.readFile('q')).sha256,
          b_p: (await agentB.readFile('p')).sha256,
          b_q: (await agentB.readFile('q')).sha256,
          a_cursor: stateA.cursor,
          b_cursor: stateB.cursor,
          a_last_ack: stateA.last_ack,
          b_last_ack: stateB.last_ack,
          server_head: events.events.at(-1)?.seq ?? 0,
          server_p_version: pEntry?.version ?? null,
          server_q_version: qEntry?.version ?? null,
          sqlite_a_sha256: await hashFile(sqliteA),
          sqlite_b_sha256: await hashFile(sqliteB),
        }
        realCli = {
          cli: capabilities.cli,
          server_url: serverUrl,
          workspace_id: workspaceId,
          branch,
          device_a: args.deviceA,
          device_b: args.deviceB,
          project_a: projectA,
          project_b: projectB,
          proxy_a: agentA.proxyUrl,
          proxy_b: agentB.proxyUrl,
          capabilities: {
            supported: capabilities.supported,
            unsupported: capabilities.unsupported,
            limitations: capabilities.limitations,
            notes: capabilities.notes,
          },
          service_health: await serverRequest(serverUrl, '/healthz', args.tokenA),
          server_manifest: manifest,
          server_events: events,
          sqlite_a: { path: sqliteA, sha256: finalHashes.sqlite_a_sha256 },
          sqlite_b: { path: sqliteB, sha256: finalHashes.sqlite_b_sha256 },
        }
      }),
    )

    const keepRemoteLocal = textContent('keep-remote-B-local\n')
    const keepRemoteRemote = textContent('keep-remote-A-remote\n')
    const mergeLocal = textContent('merge-B-local\n')
    const mergeRemote = textContent('merge-A-remote\n')
    const mergeResult = textContent('merge-result-both-sides\n')
    const deleteLocal = textContent('accept-delete-B-local\n')

    scenarios.push(
      await runScenario('real-cli-conflict-keep-local', timeline, async (ctx) => {
        const baseCursor = (await agentB.getState()).cursor
        const listed = await agentB.listConflicts()
        ctx.record('conflict list CLI exit', 0, listed.exit_code)
        const pConflicts = listed.conflicts.filter((conflict) => conflict.path === 'p')
        ctx.recordTrue('open conflict for p exists', pConflicts.length > 0)
        ctx.recordTrue(
          'conflict ids are positive integers',
          pConflicts.every((conflict) => Number.isInteger(Number(conflict.id)) && Number(conflict.id) > 0),
        )
        const first = pConflicts[0]
        ctx.record('conflict local sha256', stale.sha256, first.local_sha256)
        ctx.record('conflict remote sha256', v10.sha256, first.remote_sha256)
        ctx.record('conflict status', 'open', first.resolved ? 'resolved' : 'open')
        ctx.record(
          'conflict local copy sha256',
          stale.sha256,
          await conflictCopySha256(projectB, first.local_copy),
        )
        ctx.record(
          'conflict remote copy sha256',
          v10.sha256,
          await conflictCopySha256(projectB, first.remote_copy),
        )
        ctx.metrics.keep_local_conflict_count = pConflicts.length

        const resolved = await resolveAllForPath(agentB, 'p', 'keep-local')
        ctx.record('resolved conflict records', pConflicts.length, resolved.results.length)
        ctx.recordTrue(
          'all keep-local resolves ok',
          resolved.results.every((result) => result.ok),
        )
        const last = resolved.last
        ctx.record('resolve action', 'keep-local', last.resolve.action)
        ctx.record('resolve path', 'p', last.resolve.path)
        ctx.record('resolve local sha256', stale.sha256, last.resolve.local_sha256)
        ctx.recordTrue('resolve ran a real sync', Boolean(last.sync))
        ctx.record('post-resolve sync exit', 0, last.sync.exit_code)
        ctx.record('post-resolve uploads committed', 1, last.sync.submitted)
        ctx.record('B cursor after keep-local', baseCursor + 1, last.sync.cursor)
        ctx.record(
          'B p sha256 after keep-local',
          stale.sha256,
          (await agentB.readFile('p')).sha256,
        )
        const syncA = await agentA.sync()
        ctx.record('A applied keep-local', 1, syncA.applied)
        ctx.record('A cursor after keep-local', baseCursor + 1, syncA.cursor)
        ctx.record(
          'A p sha256 after keep-local',
          stale.sha256,
          (await agentA.readFile('p')).sha256,
        )
        ctx.record(
          'keep-local copies unchanged',
          true,
          (await conflictCopySha256(projectB, first.local_copy)) === stale.sha256 &&
            (await conflictCopySha256(projectB, first.remote_copy)) === v10.sha256,
        )
      }),
    )

    scenarios.push(
      await runScenario('real-cli-conflict-keep-remote', timeline, async (ctx) => {
        const baseCursor = (await agentB.getState()).cursor
        await agentB.disconnect()
        await agentB.writeFile('p', keepRemoteLocal.text)
        const offline = await agentB.sync()
        ctx.record('B offline sync exit', 3, offline.exit_code)
        ctx.record('B cursor while offline', baseCursor, offline.cursor)

        await agentA.writeFile('p', keepRemoteRemote.text)
        const syncARemote = await agentA.sync()
        ctx.record('A remote upload exit', 0, syncARemote.exit_code)
        ctx.record('A remote upload committed', 1, syncARemote.submitted)
        ctx.record('A cursor after remote upload', baseCursor + 1, syncARemote.cursor)

        const reconnected = await agentB.reconnect()
        ctx.record('B reconnect exit', 0, reconnected.exit_code)
        ctx.recordTrue('B reconnect reports conflict', reconnected.conflicts >= 1)
        ctx.record('B cursor after reconnect', baseCursor + 1, reconnected.cursor)

        const pConflicts = (await agentB.listConflicts()).conflicts.filter(
          (conflict) => conflict.path === 'p',
        )
        ctx.recordTrue('keep-remote conflict for p exists', pConflicts.length > 0)
        const first = pConflicts[0]
        ctx.record('keep-remote local sha256', keepRemoteLocal.sha256, first.local_sha256)
        ctx.record('keep-remote remote sha256', keepRemoteRemote.sha256, first.remote_sha256)
        ctx.record(
          'keep-remote local copy sha256',
          keepRemoteLocal.sha256,
          await conflictCopySha256(projectB, first.local_copy),
        )
        ctx.record(
          'keep-remote remote copy sha256',
          keepRemoteRemote.sha256,
          await conflictCopySha256(projectB, first.remote_copy),
        )
        ctx.metrics.keep_remote_conflict_count = pConflicts.length

        const resolved = await resolveAllForPath(agentB, 'p', 'keep-remote')
        ctx.recordTrue(
          'all keep-remote resolves ok',
          resolved.results.every((result) => result.ok),
        )
        const last = resolved.last
        ctx.record('resolve action', 'keep-remote', last.resolve.action)
        ctx.record('post-resolve sync exit', 0, last.sync.exit_code)
        ctx.record('post-resolve uploads committed', 0, last.sync.submitted)
        ctx.record('B cursor after keep-remote', baseCursor + 1, last.sync.cursor)
        ctx.record(
          'B p sha256 after keep-remote',
          keepRemoteRemote.sha256,
          (await agentB.readFile('p')).sha256,
        )
        ctx.record(
          'A p sha256 after keep-remote',
          keepRemoteRemote.sha256,
          (await agentA.readFile('p')).sha256,
        )
      }),
    )

    scenarios.push(
      await runScenario('real-cli-conflict-merge', timeline, async (ctx) => {
        const baseCursor = (await agentB.getState()).cursor
        await agentB.disconnect()
        await agentB.writeFile('p', mergeLocal.text)
        const offline = await agentB.sync()
        ctx.record('B offline sync exit', 3, offline.exit_code)
        ctx.record('B cursor while offline', baseCursor, offline.cursor)

        await agentA.writeFile('p', mergeRemote.text)
        const syncARemote = await agentA.sync()
        ctx.record('A remote upload exit', 0, syncARemote.exit_code)
        ctx.record('A remote upload committed', 1, syncARemote.submitted)
        ctx.record('A cursor after remote upload', baseCursor + 1, syncARemote.cursor)

        const reconnected = await agentB.reconnect()
        ctx.record('B reconnect exit', 0, reconnected.exit_code)
        ctx.recordTrue('B reconnect reports conflict', reconnected.conflicts >= 1)
        ctx.record('B cursor after reconnect', baseCursor + 1, reconnected.cursor)

        const pConflicts = (await agentB.listConflicts()).conflicts.filter(
          (conflict) => conflict.path === 'p',
        )
        ctx.recordTrue('merge conflict for p exists', pConflicts.length > 0)
        const first = pConflicts[0]
        ctx.record('merge local sha256', mergeLocal.sha256, first.local_sha256)
        ctx.record('merge remote sha256', mergeRemote.sha256, first.remote_sha256)
        ctx.metrics.merge_conflict_count = pConflicts.length

        const resolved = await resolveAllForPath(agentB, 'p', 'merge', mergeResult.text)
        ctx.recordTrue(
          'all merge resolves ok',
          resolved.results.every((result) => result.ok),
        )
        const last = resolved.last
        ctx.record('resolve action', 'merge', last.resolve.action)
        ctx.record('merged file sha256', mergeResult.sha256, last.merged_sha256)
        ctx.record('post-resolve sync exit', 0, last.sync.exit_code)
        ctx.record('post-resolve uploads committed', 1, last.sync.submitted)
        ctx.record('B cursor after merge', baseCursor + 2, last.sync.cursor)
        ctx.record(
          'B p sha256 after merge',
          mergeResult.sha256,
          (await agentB.readFile('p')).sha256,
        )
        const syncA = await agentA.sync()
        ctx.record('A applied merge', 1, syncA.applied)
        ctx.record('A cursor after merge', baseCursor + 2, syncA.cursor)
        ctx.record(
          'A p sha256 after merge',
          mergeResult.sha256,
          (await agentA.readFile('p')).sha256,
        )
      }),
    )

    scenarios.push(
      await runScenario('real-cli-conflict-accept-delete', timeline, async (ctx) => {
        const baseCursor = (await agentB.getState()).cursor
        await agentB.disconnect()
        await agentB.writeFile('p', deleteLocal.text)
        const offline = await agentB.sync()
        ctx.record('B offline sync exit', 3, offline.exit_code)
        ctx.record('B cursor while offline', baseCursor, offline.cursor)

        const deletedA = await agentA.deleteFile('p')
        ctx.record('A delete local file', true, deletedA.deleted)
        const syncADelete = await agentA.sync()
        ctx.record('A delete sync exit', 0, syncADelete.exit_code)
        ctx.record('A delete upload committed', 1, syncADelete.submitted)
        ctx.record('A cursor after delete', baseCursor + 1, syncADelete.cursor)

        const reconnected = await agentB.reconnect()
        ctx.record('B reconnect exit', 0, reconnected.exit_code)
        ctx.recordTrue('B reconnect reports conflict', reconnected.conflicts >= 1)
        ctx.record('B cursor after reconnect', baseCursor + 1, reconnected.cursor)
        ctx.record('B main path preserved', true, await pathExists(join(projectB, 'p')))

        const pConflicts = (await agentB.listConflicts()).conflicts.filter(
          (conflict) => conflict.path === 'p',
        )
        ctx.recordTrue('accept-delete conflict for p exists', pConflicts.length > 0)
        const first = pConflicts[0]
        ctx.record('accept-delete local sha256', deleteLocal.sha256, first.local_sha256)
        ctx.record('accept-delete remote sha256', null, first.remote_sha256)
        ctx.record('accept-delete remote deleted flag', true, first.remote_deleted)
        const remoteMarker = JSON.parse(
          await readFile(join(projectB, '.lanxi-sync', first.remote_copy), 'utf8'),
        )
        ctx.record('accept-delete remote marker', true, remoteMarker.remote_deleted)
        ctx.record(
          'accept-delete local copy sha256',
          deleteLocal.sha256,
          await conflictCopySha256(projectB, first.local_copy),
        )
        ctx.metrics.accept_delete_conflict_count = pConflicts.length

        const resolved = await resolveAllForPath(agentB, 'p', 'accept-delete')
        ctx.recordTrue(
          'all accept-delete resolves ok',
          resolved.results.every((result) => result.ok),
        )
        const last = resolved.last
        ctx.record('resolve action', 'accept-delete', last.resolve.action)
        ctx.record('post-resolve sync exit', 0, last.sync.exit_code)
        ctx.record('post-resolve uploads committed', 0, last.sync.submitted)
        ctx.record('B cursor after accept-delete', baseCursor + 1, last.sync.cursor)
        ctx.record('B p deleted', false, await pathExists(join(projectB, 'p')))
        ctx.record('A p deleted', false, await pathExists(join(projectA, 'p')))
      }),
    )

    scenarios.push(
      await runScenario('real-cli-four-tier-scheduling-and-manual-merge', timeline, async (ctx) => {
        const startCursor = (await agentB.getState()).cursor
        const high = await agentB.setPolicy('high')
        ctx.record('high policy', 'high', high.policy)
        ctx.recordTrue('high is due immediately', high.schedule?.due === true)
        const highFile = textContent('schedule-high\n')
        await agentB.writeFile('s-high', highFile.text)
        const highSync = await agentB.scheduledSync()
        ctx.record('high scheduled skipped', false, highSync.skipped)
        ctx.record('high scheduled exit', 0, highSync.exit_code)
        ctx.record('high scheduled uploads', 1, highSync.submitted)
        ctx.record('cursor after high', startCursor + 1, highSync.cursor)

        const twelve = await agentB.setPolicy('12h')
        const nowSeconds = Math.floor(Date.now() / 1000)
        ctx.record('12h policy', '12h', twelve.policy)
        ctx.recordTrue(
          '12h next_due_at is about 12 hours ahead',
          twelve.next_due_at >= nowSeconds + 11 * 3600 &&
            twelve.next_due_at <= nowSeconds + 12 * 3600 + 120,
        )
        const twelveFile = textContent('schedule-12h\n')
        await agentB.writeFile('s-12h', twelveFile.text)
        const skip12 = await agentB.scheduledSync()
        ctx.record('12h scheduled skipped', true, skip12.skipped)
        ctx.record('12h skip reason', 'not_due', skip12.reason)
        ctx.record('12h cursor unchanged', startCursor + 1, skip12.cursor)

        const twentyFour = await agentB.setPolicy('24h')
        ctx.record('24h policy', '24h', twentyFour.policy)
        ctx.recordTrue(
          '24h next_due_at is about 24 hours ahead',
          twentyFour.next_due_at >= nowSeconds + 23 * 3600 &&
            twentyFour.next_due_at <= nowSeconds + 24 * 3600 + 120,
        )
        const twentyFourFile = textContent('schedule-24h\n')
        await agentB.writeFile('s-24h', twentyFourFile.text)
        const skip24 = await agentB.scheduledSync()
        ctx.record('24h scheduled skipped', true, skip24.skipped)
        ctx.record('24h skip reason', 'not_due', skip24.reason)
        ctx.record('24h cursor unchanged', startCursor + 1, skip24.cursor)

        const manual = await agentB.manualMerge()
        ctx.record('manual merge command', 'merge', manual.command)
        ctx.record('manual merge report flag', true, manual.manual)
        ctx.record('manual merge exit', 0, manual.exit_code)
        ctx.record('manual merge uploads pending 12h/24h', 2, manual.submitted)
        ctx.record('cursor after manual merge', startCursor + 3, manual.cursor)
        ctx.recordTrue(
          '24h next_due_at refreshed after manual success',
          manual.state?.schedule?.next_due_at >= nowSeconds + 23 * 3600,
        )
        const syncA1 = await agentA.sync()
        ctx.record('A applied scheduled/manual files', 3, syncA1.applied)
        ctx.record('A cursor after manual merge', startCursor + 3, syncA1.cursor)
        ctx.record(
          'A s-12h sha256',
          twelveFile.sha256,
          (await agentA.readFile('s-12h')).sha256,
        )
        ctx.record(
          'A s-24h sha256',
          twentyFourFile.sha256,
          (await agentA.readFile('s-24h')).sha256,
        )

        const enterPolicy = await agentB.setPolicy('on-enter')
        ctx.record('on-enter policy', 'on-enter', enterPolicy.policy)
        ctx.record('on-enter not due before enter', false, enterPolicy.schedule?.due)
        const enterFile = textContent('schedule-enter\n')
        await agentB.writeFile('s-enter', enterFile.text)
        const enterResult = await agentB.enterProject(3000)
        ctx.record('on-enter CLI entered', true, enterResult.entered)
        ctx.recordTrue(
          'on-enter recorded enter time',
          Number.isInteger(enterResult.schedule?.enter_requested_at),
        )
        ctx.recordTrue('on-enter waited for delay', enterResult.elapsed_ms >= 2800)
        ctx.recordTrue('on-enter ran a real sync', Boolean(enterResult.report))
        ctx.record('on-enter uploads', 1, enterResult.report?.uploads_committed)
        ctx.record('on-enter cursor', startCursor + 4, enterResult.state?.cursor)
        ctx.metrics.on_enter_elapsed_ms = enterResult.elapsed_ms
        const syncA2 = await agentA.sync()
        ctx.record('A applied on-enter file', 1, syncA2.applied)
        ctx.record(
          'A s-enter sha256',
          enterFile.sha256,
          (await agentA.readFile('s-enter')).sha256,
        )

        await runProcess('git', ['checkout', '-q', '-b', 'feature'], { cwd: projectB })
        const branchFile = textContent('schedule-branch-blocked\n')
        await agentB.writeFile('s-branch', branchFile.text)
        const branchMerge = await agentB.manualMerge()
        ctx.record('branch-blocked merge exit', 2, branchMerge.exit_code)
        ctx.record('branch-blocked paused', true, branchMerge.report?.paused)
        ctx.recordTrue(
          'branch-blocked reason',
          String(branchMerge.report?.paused_reason ?? '').includes('branch_mismatch'),
        )
        ctx.record('branch-blocked uploads', 0, branchMerge.submitted)
        ctx.record('branch-blocked cursor unchanged', startCursor + 4, branchMerge.cursor)
        await runProcess('git', ['checkout', '-q', 'main'], { cwd: projectB })

        const held = await agentA.lease('acquire')
        ctx.record('A lease acquired for write-permission check', true, held.ok)
        const leaseFile = textContent('schedule-lease-held\n')
        await agentB.writeFile('s-lease', leaseFile.text)
        const leaseBlocked = await agentB.manualMerge()
        ctx.record('lease-held merge exit', 3, leaseBlocked.exit_code)
        ctx.recordTrue(
          'lease-held merge reports lease_held',
          (leaseBlocked.report?.errors ?? []).some((message) =>
            String(message).includes('lease_held'),
          ),
        )
        ctx.record('lease-held merge uploads', 0, leaseBlocked.submitted)
        ctx.record('lease-held cursor unchanged', startCursor + 4, leaseBlocked.cursor)
        const released = await agentA.lease('release')
        ctx.record('A lease released for write-permission check', true, released.ok)
        const retry = await agentB.manualMerge()
        ctx.record('merge after release exit', 0, retry.exit_code)
        ctx.record('merge after release uploads', 2, retry.submitted)
        ctx.record('cursor after branch/lease files', startCursor + 6, retry.cursor)

        const syncA3 = await agentA.sync()
        ctx.record('A applied branch/lease files', 2, syncA3.applied)
        ctx.record('A cursor after branch/lease files', startCursor + 6, syncA3.cursor)
        ctx.record(
          'A s-branch sha256',
          branchFile.sha256,
          (await agentA.readFile('s-branch')).sha256,
        )
        ctx.record(
          'A s-lease sha256',
          leaseFile.sha256,
          (await agentA.readFile('s-lease')).sha256,
        )
        ctx.metrics.schedule_events = 6
      }),
    )

    scenarios.push(
      await runScenario('real-cli-lease-lifecycle-and-fencing', timeline, async (ctx) => {
        const initial = await agentA.lease('status')
        ctx.record('lease status CLI exit', 0, initial.exit_code)
        ctx.record('no persisted lease before acquire', null, initial.lease)

        const acquired = await agentA.lease('acquire')
        ctx.record('A lease acquire exit', 0, acquired.exit_code)
        ctx.recordTrue('A lease acquire ok', acquired.ok)
        ctx.recordTrue('A lease has id', Boolean(acquired.lease?.lease_id))
        ctx.recordTrue('A lease has fencing token', Number(acquired.lease?.fencing_token) > 0)
        const tokenA = acquired.lease.fencing_token

        const renewed = await agentA.lease('renew')
        ctx.record('A lease renew exit', 0, renewed.exit_code)
        ctx.record('A lease renew same id', acquired.lease.lease_id, renewed.lease?.lease_id)
        ctx.recordTrue(
          'A lease renew extends expiry',
          renewed.lease?.expires_at >= acquired.lease.expires_at,
        )

        const heldByB = await agentB.lease('acquire')
        ctx.record('B lease acquire while A holds exit', 1, heldByB.exit_code)
        ctx.record('B lease acquire while A holds ok', false, heldByB.ok)
        ctx.recordTrue(
          'B lease acquire reports lease_held',
          String(heldByB.error ?? '').includes('lease_held'),
        )

        const expiresAt = renewed.lease?.expires_at ?? Math.floor(Date.now() / 1000) + 31
        const waitMs = Math.max(
          0,
          (expiresAt - Math.floor(Date.now() / 1000) + 2) * 1000,
        )
        ctx.note('lease.wait', `wait ${waitMs} ms for A lease expiry`)
        ctx.metrics.lease_wait_ms = waitMs
        await new Promise((resolvePromise) => setTimeout(resolvePromise, waitMs))

        const acquiredB = await agentB.lease('acquire')
        ctx.record('B lease acquire after expiry exit', 0, acquiredB.exit_code)
        ctx.recordTrue('B lease acquire after expiry ok', acquiredB.ok)
        ctx.recordTrue(
          'B fencing token is newer',
          Number(acquiredB.lease?.fencing_token) > tokenA,
        )

        const staleRenew = await agentA.lease('renew')
        ctx.record('stale A lease renew exit', 1, staleRenew.exit_code)
        ctx.record('stale A lease renew ok', false, staleRenew.ok)
        ctx.recordTrue(
          'old writer rejected with lease_fenced/lease_expired',
          /lease_(fenced|expired)/.test(String(staleRenew.error ?? '')),
        )
        ctx.metrics.stale_lease_error = String(staleRenew.error ?? '')

        const releasedB = await agentB.lease('release')
        ctx.record('B lease release exit', 0, releasedB.exit_code)
        ctx.recordTrue('B lease release ok', releasedB.ok)
        ctx.record(
          'B released lease id',
          acquiredB.lease.lease_id,
          releasedB.lease?.lease_id,
        )
      }),
    )
  } finally {
    await agentA.close()
    await agentB.close()
  }

  for (const [device, logDir] of [
    ['device_A', logDirA],
    ['device_B', logDirB],
  ]) {
    for (const [name, target] of [
      ['cli-calls.jsonl', `real-cli-${device}-cli-calls.jsonl`],
      ['proxy-requests.jsonl', `real-cli-${device}-proxy-requests.jsonl`],
    ]) {
      try {
        await copyFile(join(logDir, name), join(evidenceDir, target))
      } catch {
        // 某条日志可能因场景提前失败而不存在；结果里的断言会体现失败原因。
      }
    }
  }
  if (realCli) {
    await writeFile(
      join(evidenceDir, 'real-cli-server-snapshot.json'),
      `${JSON.stringify(
        { manifest: realCli.server_manifest, events: realCli.server_events },
        null,
        2,
      )}\n`,
    )
    await writeFile(
      join(evidenceDir, 'real-cli-capabilities.json'),
      `${JSON.stringify(realCli.capabilities, null, 2)}\n`,
    )
  }

  return {
    mode: 'real-cli',
    scenarios,
    timeline,
    finalHashes,
    realIntegration:
      'real lanxi-sync CLI (A0) ↔ real Go service (B0) ↔ PostgreSQL; four-tier scheduling/manual merge, standalone lease lifecycle/fencing and conflict resolution exercised through the real CLI',
    realCli,
    pendingUpstream,
  }
}

/* ------------------------------------------------------------------ */
/* 主流程                                                              */
/* ------------------------------------------------------------------ */

const args = parseArgs(process.argv.slice(2))
if ((args.agentA && !args.agentB) || (!args.agentA && args.agentB)) {
  console.error('必须同时提供 --agent-a 与 --agent-b')
  process.exit(2)
}
if (args.selftestAgents && (args.agentA || args.agentB)) {
  console.error('--selftest-agents 不能与真实 --agent-a/--agent-b 同时使用')
  process.exit(2)
}
if (args.lanxiSync) {
  if (args.agentA || args.agentB || args.selftestAgents) {
    console.error('--lanxi-sync 不能与 --agent-a/--agent-b 或 --selftest-agents 同时使用')
    process.exit(2)
  }
  if (!args.serverUrl) {
    console.error('--lanxi-sync 必须同时提供 --server-url')
    process.exit(2)
  }
} else if (args.serverUrl) {
  console.error('--server-url 只能与 --lanxi-sync 一起使用')
  process.exit(2)
}

const stampValue = stamp()
const evidenceDir = args.evidence
  ? resolve(args.evidence)
  : join(here, 'evidence', `dual-${stampValue}`)
const workDir = args.work
  ? resolve(args.work)
  : join(repoRoot, '.local-evidence', `c1-dual-${stampValue}`)
await mkdir(evidenceDir, { recursive: true })
await mkdir(workDir, { recursive: true })

let run
let closeAgents = null
try {
  if (args.agentA && args.agentB) {
    run = await runAgentScenarios(new AgentClient(args.agentA), new AgentClient(args.agentB), args)
  } else if (args.selftestAgents) {
    const pair = await createFakeAgentPair(fixtures)
    closeAgents = pair.close
    run = await runAgentScenarios(
      new AgentClient(pair.agentAUrl),
      new AgentClient(pair.agentBUrl),
      args,
      {
        beforeResolve: async () => {
          // 越过夹具中 A 的租约到期时间，让 B 取得新代次。
          pair.clock.value = fixtures.timeline.t0 + 31
        },
      },
    )
    run.mode = 'agents-selftest'
    run.realIntegration = 'agent contract self-tested with fake agents; real A1/B1 pending'
  } else if (args.lanxiSync) {
    run = await runRealCliScenarios(args, workDir, evidenceDir)
  } else {
    run = await runFixtureScenarios()
  }
} catch (error) {
  console.error(error)
  const failure = {
    generated_at: new Date().toISOString(),
    mode: args.lanxiSync
      ? 'real-cli'
      : args.selftestAgents
        ? 'agents-selftest'
        : args.agentA
          ? 'agents'
          : 'fixtures',
    error: String(error?.stack ?? error),
  }
  await writeFile(join(evidenceDir, 'result.json'), `${JSON.stringify(failure, null, 2)}\n`)
  await closeAgents?.()
  process.exit(1)
}
await closeAgents?.()

const allAssertions = run.scenarios.flatMap((scenario) =>
  scenario.assertions.map((assertion) => ({ scenario: scenario.name, ...assertion })),
)
const failures = allAssertions.filter((assertion) => !assertion.ok)
const fixtureSha = await sha256Hex(await readFile(fixturesPath))
const result = {
  check: 'C1 dual-client acceptance',
  generated_at: new Date().toISOString(),
  mode: run.mode,
  protocol_version: fixtures.protocol_version,
  fixture_id: fixtures.fixture_id,
  fixtures_sha256: fixtureSha,
  all_passed: failures.length === 0 && run.scenarios.every((scenario) => scenario.ok),
  totals: {
    scenarios: run.scenarios.length,
    assertions: allAssertions.length,
    failed: failures.length,
  },
  scenarios: run.scenarios,
  final_hashes: run.finalHashes,
  real_integration: run.realIntegration,
  real_cli: run.realCli ?? null,
  pending_upstream_interfaces: run.pendingUpstream ?? [],
  evidence_dir: evidenceDir,
  work_dir: workDir,
  environment: {
    node: process.version,
    platform: process.platform,
    arch: process.arch,
  },
}
await writeFile(join(evidenceDir, 'result.json'), `${JSON.stringify(result, null, 2)}\n`)
await writeFile(
  join(evidenceDir, 'hashes.json'),
  `${JSON.stringify(
    {
      fixtures_sha256: fixtureSha,
      contents: Object.fromEntries(
        Object.entries(fixtures.contents).map(([key, content]) => [
          key,
          { sha256: content.sha256, size: content.size },
        ]),
      ),
      final_hashes: run.finalHashes,
      real_cli: run.realCli
        ? {
            cli: run.realCli.cli,
            server_url: run.realCli.server_url,
            sqlite_a: run.realCli.sqlite_a,
            sqlite_b: run.realCli.sqlite_b,
          }
        : null,
    },
    null,
    2,
  )}\n`,
)
const timelineText = run.timeline
  .map((entry) => JSON.stringify({ at: new Date().toISOString(), ...entry }))
  .join('\n')
await writeFile(join(workDir, 'timeline.jsonl'), `${timelineText}\n`)
await writeFile(join(evidenceDir, 'timeline.jsonl'), `${timelineText}\n`)

const summary = [
  `C1 dual-client acceptance — ${run.mode} — ${
    result.all_passed ? 'ALL PASSED' : 'FAILED'
  }`,
  `protocol ${fixtures.protocol_version} fixture ${fixtures.fixture_id}`,
  `scenarios ${result.totals.scenarios}, assertions ${result.totals.assertions}, failed ${result.totals.failed}`,
  `fixtures.json sha256 ${fixtureSha}`,
  '',
  ...run.scenarios.map(
    (scenario) =>
      `${scenario.ok ? 'PASS' : 'FAIL'} ${scenario.name} (${scenario.elapsed_ms} ms, ${
        scenario.assertions.length
      } assertions)${scenario.error ? ` — ${scenario.error.split('\n')[0]}` : ''}`,
  ),
  '',
  `real integration: ${run.realIntegration}`,
  ...(run.pendingUpstream?.length
    ? [
        '',
        'pending upstream interfaces:',
        ...run.pendingUpstream.map(
          (entry) => `- ${entry.operation}: ${entry.upstream_request}`,
        ),
      ]
    : []),
]
await writeFile(join(evidenceDir, 'summary.txt'), `${summary.join('\n')}\n`)
console.log(`\n${summary.join('\n')}`)
console.log(`\nevidence: ${evidenceDir}`)
console.log(`full log: ${workDir}`)

if (!result.all_passed) process.exitCode = 1
