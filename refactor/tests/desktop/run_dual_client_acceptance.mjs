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

import { mkdir, readFile, writeFile } from 'node:fs/promises'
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

  const finalHashes = {
    a_p: a.getLocalFile('p')?.sha256 ?? null,
    b_p: b.getLocalFile('p')?.sha256 ?? null,
    coordinator_head: coordinator.headSeq,
    coordinator_events: coordinator.eventCount(),
    a_cursor: a.cursor,
    b_cursor: b.cursor,
  }
  return {
    mode: 'fixtures',
    scenarios,
    timeline,
    finalHashes,
    realIntegration: 'pending: A1 (Rust local core) and B1 (Go coordinator) not delivered to this copy',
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
  } else {
    run = await runFixtureScenarios()
  }
} catch (error) {
  console.error(error)
  const failure = {
    generated_at: new Date().toISOString(),
    mode: args.selftestAgents ? 'agents-selftest' : args.agentA ? 'agents' : 'fixtures',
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
]
await writeFile(join(evidenceDir, 'summary.txt'), `${summary.join('\n')}\n`)
console.log(`\n${summary.join('\n')}`)
console.log(`\nevidence: ${evidenceDir}`)
console.log(`full log: ${workDir}`)

if (!result.all_passed) process.exitCode = 1
