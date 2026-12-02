#!/usr/bin/env node
/**
 * C1 固定样例检查。
 *
 * 在 refactor/desktop 执行 `npm run build:lib` 后运行：
 *   node refactor/tests/desktop/run_checks.mjs
 */

import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  ackSnapshot,
  applyPostSnapshotEvent,
  buildDemoScenarios,
  canonicalRequest,
  createConflict,
  createSnapshotCheck,
  decideSchedule,
  deriveProjectPhase,
  isAutoUploadExcluded,
  recoverApplyRecord,
  reopenConflict,
  requestDigest,
  resolveConflict,
  sha256Hex,
  shouldRecordOnly,
  snapshotFullyVerified,
  verifySnapshotEntry,
} from '../../desktop/dist-lib/sync/index.js'
import { registerConversationChecks } from './conversation-checks.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const repoRoot = resolve(here, '../../..')
const fixturesPath = join(repoRoot, 'refactor/docs/protocol-draft/fixtures.json')
const evidenceRoot = join(here, 'evidence')

const fixtures = JSON.parse(await readFile(fixturesPath, 'utf8'))
const assertions = []

function stamp() {
  const iso = new Date().toISOString().replace(/[-:]/g, '').replace(/\.\d+Z$/, 'Z')
  return `${iso}-${Math.random().toString(16).slice(2, 8)}`
}

function assert(condition, message) {
  if (!condition) throw new Error(message)
}

function eq(actual, expected, label) {
  const a = JSON.stringify(actual)
  const e = JSON.stringify(expected)
  if (a !== e) throw new Error(`${label}: expected ${e}, got ${a}`)
}

async function runCheck(category, name, fn) {
  try {
    const detail = await fn()
    assertions.push({ category, name, ok: true, detail: detail ?? null })
    console.log(`[PASS] ${category} / ${name}${detail ? ` — ${detail}` : ''}`)
  } catch (error) {
    assertions.push({ category, name, ok: false, detail: String(error?.stack ?? error) })
    console.log(`[FAIL] ${category} / ${name} — ${String(error)}`)
  }
}

/* ------------------------------------------------------------------ */
/* 1. 固定夹具字节与哈希                                               */
/* ------------------------------------------------------------------ */

await runCheck('fixtures', 'contents sha256 and size match B0 bytes', async () => {
  const rows = []
  for (const [key, content] of Object.entries(fixtures.contents)) {
    const hash = await sha256Hex(content.text)
    const size = new TextEncoder().encode(content.text).byteLength
    eq(hash, content.sha256, `content ${key} sha256`)
    eq(size, content.size, `content ${key} size`)
    rows.push(`${key}=${hash.slice(0, 16)}…/${size}B`)
  }
  return rows.join(', ')
})

/* ------------------------------------------------------------------ */
/* 2. 规范化请求摘要                                                   */
/* ------------------------------------------------------------------ */

await runCheck('protocol', 'canonical request digest matches all fixtures', async () => {
  const expectedCanonical =
    '{"branch":"main","device_id":"device_A","operation":{"base_version":7,"path":"p","sha256":"0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263","size":39,"type":"file.updated"},"operation_id":"op-1","workspace_id":"workspace_W"}'
  const op1 = fixtures.operations['op-1']
  eq(
    canonicalRequest({
      workspace_id: fixtures.workspace.workspace_id,
      device_id: op1.device_id,
      branch: op1.branch,
      operation_id: op1.operation_id,
      operation: {
        type: op1.type,
        path: op1.path,
        base_version: op1.base_version,
        sha256: op1.sha256,
        size: op1.size,
      },
    }),
    expectedCanonical,
    'op-1 canonical string',
  )

  for (const [key, operation] of Object.entries(fixtures.operations)) {
    const digest = await requestDigest({
      workspace_id: fixtures.workspace.workspace_id,
      device_id: operation.device_id,
      branch: operation.branch,
      operation_id: operation.operation_id,
      operation: {
        type: operation.type,
        path: operation.path,
        base_version: operation.base_version,
        sha256: operation.sha256,
        size: operation.size,
      },
    })
    eq(digest, operation.request_digest, `operation ${key} digest`)
  }
  return `${Object.keys(fixtures.operations).length} operations`
})

/* ------------------------------------------------------------------ */
/* 3. 固定样例状态                                                     */
/* ------------------------------------------------------------------ */

const scenarios = buildDemoScenarios(fixtures)
const byId = new Map(scenarios.map((scenario) => [scenario.id, scenario]))

await runCheck('samples', 'waiting (schedule) is distinct from conflict', async () => {
  const scenario = byId.get('waiting-schedule')
  assert(scenario, 'waiting-schedule scenario exists')
  eq(scenario.project.phase, 'waiting', 'waiting phase')
  eq(scenario.project.waitReason, 'schedule', 'wait reason')
  eq(scenario.project.pending.length, 1, 'pending count')
  eq(
    scenario.project.nextRunAt,
    fixtures.timeline.t0 - 3600 + 12 * 60 * 60 * 1000,
    'next run at last success + 12h',
  )
  const conflict = byId.get('conflict-edit')
  assert(conflict.project.phase === 'conflict', 'conflict phase is different')
  assert(
    scenario.project.phase !== conflict.project.phase,
    'waiting and conflict must be distinguishable',
  )
  return `waiting=${scenario.project.phase}, conflict=${conflict.project.phase}`
})

await runCheck('samples', 'waiting (lease) shows write access blocked', async () => {
  const scenario = byId.get('waiting-lease')
  eq(scenario.project.phase, 'waiting', 'phase')
  eq(scenario.project.waitReason, 'lease', 'wait reason')
  eq(scenario.project.lease.fencingToken, 17, 'fencing token')
  eq(scenario.project.pending.length, 1, 'local edit retained')
  return 'lease-A-17, local edit queued'
})

await runCheck('samples', 'write failure keeps cursor and forbids ACK', async () => {
  const scenario = byId.get('write-failed')
  eq(scenario.project.phase, 'write-failed', 'phase')
  eq(scenario.project.cursor, 40, 'cursor')
  eq(scenario.project.headSeq, 41, 'head seq')
  eq(scenario.project.ackAllowed, false, 'ack forbidden')
  eq(scenario.project.writeFailure.ackForbiddenSeq, 41, 'forbidden seq')
  eq(
    scenario.project.writeFailure.targetSha256,
    fixtures.contents.v8.sha256,
    'target hash',
  )
  return 'cursor 40, ACK 41 forbidden'
})

await runCheck('samples', 'conflict shows both sides with hashes', async () => {
  const scenario = byId.get('conflict-edit')
  eq(scenario.project.phase, 'conflict', 'phase')
  const conflict = scenario.project.conflicts[0]
  eq(conflict.local.sha256, fixtures.contents.stale.sha256, 'local hash')
  eq(conflict.remote.sha256, fixtures.contents.v8.sha256, 'remote hash')
  eq(conflict.local.deleted, false, 'local exists')
  eq(conflict.remote.deleted, false, 'remote exists')
  eq(conflict.copyPath, 'p.conflict-device_B', 'conflict copy path')
  eq(conflict.remoteVersion, 8, 'remote version')
  eq(scenario.project.ackAllowed, true, 'conflict persisted allows ACK')
  return 'stale vs v8, copy p.conflict-device_B'
})

await runCheck('samples', 'remote deletion vs local edit is a conflict', async () => {
  const scenario = byId.get('conflict-delete')
  const conflict = scenario.project.conflicts[0]
  eq(scenario.project.phase, 'conflict', 'phase')
  eq(conflict.remote.deleted, true, 'remote deleted')
  eq(conflict.remote.version, 2, 'tombstone version')
  eq(conflict.local.sha256, fixtures.contents.q3.sha256, 'local hash')
  return 'tombstone v2 vs q3'
})

await runCheck('samples', 'recovered apply record returns to synced', async () => {
  const scenario = byId.get('recovered-apply')
  eq(scenario.project.phase, 'synced', 'phase')
  eq(scenario.project.cursor, 41, 'cursor')
  eq(scenario.project.recovery.kind, 'apply-record', 'recovery kind')
  eq(scenario.project.ackAllowed, true, 'ack allowed')
  return 'cursor 41'
})

await runCheck('samples', 'snapshot reconciliation states', async () => {
  const reconciling = byId.get('reconciling')
  eq(reconciling.project.phase, 'recovering', 'reconciling phase')
  eq(reconciling.project.ackAllowed, false, 'ACK blocked while reconciling')
  eq(reconciling.project.recovery.snapshotSeq, 42, 'snapshot seq')
  const entries = reconciling.project.recovery.entries
  eq(entries.find((entry) => entry.path === 'p').verified, true, 'p verified')
  eq(entries.find((entry) => entry.path === 'q').verified, false, 'q pending')
  eq(reconciling.project.cursor, 40, 'cursor held')

  const reconciled = byId.get('reconciled')
  eq(reconciled.project.phase, 'synced', 'reconciled phase')
  eq(reconciled.project.cursor, 43, 'final cursor')
  eq(reconciled.project.recovery.newEventSeq, [43], 'event 43 applied')
  assert(
    reconciled.project.recovery.entries.every((entry) => entry.verified),
    'all snapshot entries verified',
  )
  return 'snapshot 42 → event 43 → cursor 43'
})

/* ------------------------------------------------------------------ */
/* 4. 四档调度                                                         */
/* ------------------------------------------------------------------ */

await runCheck('schedule', 'four policies and manual merge', async () => {
  const now = 1_000_000
  const pending = { policy: 'high', now, hasPending: true, online: true }

  const high = decideSchedule(pending)
  eq(high.immediate, true, 'high immediate')
  eq(high.dueAt, now, 'high due now')

  const twelveWaiting = decideSchedule({
    ...pending,
    policy: '12h',
    lastSuccessAt: now - 100,
  })
  eq(twelveWaiting.immediate, false, '12h waits')
  eq(twelveWaiting.dueAt, now - 100 + 12 * 3600 * 1000, '12h due')

  const twelveDue = decideSchedule({
    ...pending,
    policy: '12h',
    now: now - 100 + 12 * 3600 * 1000,
    lastSuccessAt: now - 100,
  })
  eq(twelveDue.immediate, true, '12h due fires')

  const twentyFour = decideSchedule({
    ...pending,
    policy: '24h',
    lastSuccessAt: now - 100,
  })
  eq(twentyFour.immediate, false, '24h waits')
  eq(twentyFour.dueAt, now - 100 + 24 * 3600 * 1000, '24h due')

  const notEntered = decideSchedule({ ...pending, policy: 'on-enter', enteredAt: null })
  eq(notEntered.immediate, false, 'on-enter waits for entry')
  eq(notEntered.reason, 'entry', 'on-enter reason')
  eq(notEntered.dueAt, null, 'no due before entry')

  const entered = decideSchedule({
    ...pending,
    policy: 'on-enter',
    enteredAt: now - 6000,
  })
  eq(entered.immediate, true, 'on-enter fires after 5s')

  const manual = decideSchedule({
    ...pending,
    policy: '24h',
    lastSuccessAt: now,
    manualRequestedAt: now - 1,
  })
  eq(manual.immediate, true, 'manual merge overrides schedule')
  eq(manual.reason, 'manual', 'manual reason')

  const blocked = decideSchedule({
    ...pending,
    policy: '24h',
    lastSuccessAt: now,
    manualRequestedAt: now,
    branchBlocked: '不是登记分支',
  })
  eq(blocked.immediate, false, 'manual cannot bypass branch check')
  eq(blocked.reason, 'blocked', 'blocked reason')

  eq(shouldRecordOnly('12h', true), true, '12h records only')
  eq(shouldRecordOnly('high', true), false, 'high schedules immediately')
  eq(shouldRecordOnly('24h', true, now), false, 'manual forces scheduling')
  eq(shouldRecordOnly('high', false), true, 'offline records only')
  return 'high / 12h / 24h / on-enter / manual / branch-blocked'
})

/* ------------------------------------------------------------------ */
/* 5. 应用记录恢复                                                     */
/* ------------------------------------------------------------------ */

await runCheck('recovery', 'apply record target / baseline / third content', async () => {
  const record = {
    eventId: 'evt_W_files_41',
    path: 'p',
    baselineSha256: fixtures.contents.v7.sha256,
    targetSha256: fixtures.contents.v8.sha256,
    targetVersion: 8,
    state: 'replaced',
  }
  eq(recoverApplyRecord(record, fixtures.contents.v8.sha256).kind, 'commit', 'target commits')
  eq(recoverApplyRecord(record, fixtures.contents.v7.sha256).kind, 'retry', 'baseline retries')
  eq(recoverApplyRecord(record, fixtures.contents.stale.sha256).kind, 'conflict', 'third conflicts')
  eq(recoverApplyRecord(record, null).kind, 'conflict', 'missing file conflicts')

  const deletion = {
    eventId: 'evt_delete_q',
    path: 'q',
    baselineSha256: fixtures.contents.q3.sha256,
    targetSha256: null,
    targetVersion: 4,
    state: 'prepared',
  }
  eq(recoverApplyRecord(deletion, null).kind, 'commit', 'deletion commit')
  eq(recoverApplyRecord(deletion, fixtures.contents.q3.sha256).kind, 'retry', 'deletion retry')
  return 'commit / retry / conflict cases'
})

/* ------------------------------------------------------------------ */
/* 6. 冲突解决                                                         */
/* ------------------------------------------------------------------ */

function fixtureConflict() {
  return createConflict({
    workspaceId: fixtures.workspace.workspace_id,
    branch: fixtures.workspace.branch,
    path: 'p',
    local: {
      source: 'local',
      deleted: false,
      sha256: fixtures.contents.stale.sha256,
      size: fixtures.contents.stale.size,
      text: fixtures.contents.stale.text,
      version: 7,
      deviceId: 'device_B',
    },
    remote: {
      source: 'remote',
      deleted: false,
      sha256: fixtures.contents.v8.sha256,
      size: fixtures.contents.v8.size,
      text: fixtures.contents.v8.text,
      version: 8,
      deviceId: 'device_A',
    },
    localBaseVersion: 7,
    remoteVersion: 8,
    eventId: 'evt_W_files_41',
    deviceId: 'device_B',
    detectedAt: 1795350060,
  })
}

await runCheck('conflict', 'keep local rebases on latest remote version', async () => {
  const conflict = fixtureConflict()
  const result = await resolveConflict(conflict, 'keep-local', { now: 1795350061 })
  eq(result.conflict.status, 'resolved', 'status')
  assert(result.operation, 'operation produced')
  eq(result.operation.baseVersion, 8, 'base version is latest remote')
  eq(result.operation.sha256, fixtures.contents.stale.sha256, 'local bytes kept')
  assert(
    result.operation.operationId !== 'op-1',
    'resolution uses a new operation id',
  )
  eq(result.localContent.sha256, fixtures.contents.stale.sha256, 'local content')
  eq(isAutoUploadExcluded(conflict.copyPath, [result.conflict]), true, 'conflict copy excluded')
  return result.operation.operationId
})

await runCheck('conflict', 'keep remote and accept delete', async () => {
  const conflict = fixtureConflict()
  const keepRemote = await resolveConflict(conflict, 'keep-remote')
  assert(!keepRemote.operation, 'no operation for keep-remote')
  eq(keepRemote.localContent.sha256, fixtures.contents.v8.sha256, 'remote content applied')

  const deleteConflict = createConflict({
    workspaceId: fixtures.workspace.workspace_id,
    branch: fixtures.workspace.branch,
    path: 'q',
    local: {
      source: 'local',
      deleted: false,
      sha256: fixtures.contents.q3.sha256,
      size: fixtures.contents.q3.size,
      text: fixtures.contents.q3.text,
      version: 0,
      deviceId: 'device_B',
    },
    remote: {
      source: 'remote',
      deleted: true,
      sha256: null,
      size: 0,
      version: 2,
      deviceId: 'device_A',
    },
    localBaseVersion: 0,
    remoteVersion: 2,
    eventId: 'evt_delete_q',
    deviceId: 'device_B',
    detectedAt: 1795350060,
  })
  const accepted = await resolveConflict(deleteConflict, 'accept-delete')
  assert(!accepted.operation, 'no operation for accept-delete')
  eq(accepted.localContent, null, 'local file removed')
  return 'remote adopted / deletion accepted'
})

await runCheck('conflict', 'merge hashes merged bytes and rebases', async () => {
  const conflict = fixtureConflict()
  const merged = `${fixtures.contents.v8.text}${fixtures.contents.stale.text}`
  const result = await resolveConflict(conflict, 'merge', { mergedText: merged })
  assert(result.operation, 'merge operation produced')
  eq(await sha256Hex(merged), result.operation.sha256, 'merged hash')
  eq(result.operation.baseVersion, 8, 'base version')
  eq(result.operation.size, new TextEncoder().encode(merged).byteLength, 'merged size')
  return result.operation.sha256.slice(0, 16)
})

await runCheck('conflict', 'remote movement reopens a resolved conflict', async () => {
  const conflict = fixtureConflict()
  const resolved = await resolveConflict(conflict, 'keep-local')
  const reopened = reopenConflict(
    resolved.conflict,
    {
      source: 'remote',
      deleted: false,
      sha256: fixtures.contents.v9.sha256,
      size: fixtures.contents.v9.size,
      text: fixtures.contents.v9.text,
      version: 9,
      deviceId: 'device_A',
    },
    9,
    'evt_W_files_42',
    1795350070,
  )
  eq(reopened.status, 'open', 'reopened status')
  eq(reopened.remoteVersion, 9, 'new remote version')
  assert(!reopened.resolution, 'old resolution removed')
  return 'reopened at v9'
})

/* ------------------------------------------------------------------ */
/* 7. 快照对账                                                         */
/* ------------------------------------------------------------------ */

await runCheck('recovery', 'snapshot G6 flow', async () => {
  const check = createSnapshotCheck(
    fixtures.snapshot.snapshot_id,
    fixtures.snapshot.snapshot_seq,
    fixtures.initial.b_last_ack_seq,
    fixtures.snapshot.entries.map((entry) => ({
      path: entry.path,
      version: entry.version,
      sha256: entry.sha256,
      size: entry.size,
      deleted: entry.deleted,
    })),
  )
  eq(check.cursor, 40, 'starts at after_seq')
  let threw = false
  try {
    ackSnapshot(check)
  } catch {
    threw = true
  }
  assert(threw, 'cannot ACK before verification')

  verifySnapshotEntry(check, 'p', fixtures.contents.v9.sha256)
  eq(snapshotFullyVerified(check), false, 'q still pending')
  verifySnapshotEntry(check, 'q', null)
  eq(snapshotFullyVerified(check), true, 'all verified')
  ackSnapshot(check)
  eq(check.cursor, 42, 'ACK snapshot 42')

  threw = false
  try {
    applyPostSnapshotEvent(check, 43, 'p')
  } catch {
    threw = true
  }
  assert(!threw, 'event 43 accepted after ACK')
  eq(check.cursor, 43, 'final cursor 43')
  return 'snapshot 42, event 43'
})

/* ------------------------------------------------------------------ */
/* 8. 阶段推导边界                                                     */
/* ------------------------------------------------------------------ */

await runCheck('state', 'phase precedence and ACK blocking', async () => {
  const base = {
    online: true,
    cursor: 40,
    headSeq: 41,
    pendingCount: 0,
    conflicts: [],
  }
  eq(deriveProjectPhase(base).phase, 'waiting', 'cursor behind head waits')
  eq(deriveProjectPhase({ ...base, cursor: 41 }).phase, 'synced', 'caught up synced')
  eq(
    deriveProjectPhase({ ...base, online: false }).phase,
    'offline',
    'offline outranks caught-up',
  )
  eq(
    deriveProjectPhase({ ...base, pausedReason: 'Git 合并未解决' }).phase,
    'paused',
    'paused outranks errors',
  )
  const failure = {
    eventId: 'e',
    stream: 'files',
    seq: 41,
    path: 'p',
    targetVersion: 8,
    targetSha256: null,
    baselineSha256: null,
    code: 'apply_write_failed',
    message: 'x',
    occurredAt: 0,
    ackForbiddenSeq: 41,
    retryable: true,
  }
  const failed = deriveProjectPhase({ ...base, writeFailure: failure })
  eq(failed.phase, 'write-failed', 'write failure phase')
  eq(failed.ackAllowed, false, 'write failure blocks ACK')
  eq(failed.ackBlockedSeq, 41, 'blocked seq')
  return 'waiting/synced/offline/paused/write-failed'
})

/* ------------------------------------------------------------------ */
/* 9. C2 会话同步固定样例                                              */
/* ------------------------------------------------------------------ */

await registerConversationChecks(runCheck)

/* ------------------------------------------------------------------ */
/* 输出                                                                */
/* ------------------------------------------------------------------ */

const stampValue = stamp()
const evidenceDir = join(evidenceRoot, `checks-${stampValue}`)
await mkdir(evidenceDir, { recursive: true })

const failed = assertions.filter((entry) => !entry.ok)
const fixtureSha = await sha256Hex(await readFile(fixturesPath))
const result = {
  check: 'C1 fixed samples',
  generated_at: new Date().toISOString(),
  protocol_version: fixtures.protocol_version,
  fixture_id: fixtures.fixture_id,
  fixtures_sha256: fixtureSha,
  total: assertions.length,
  passed: assertions.length - failed.length,
  failed: failed.length,
  assertions,
}
await writeFile(join(evidenceDir, 'result.json'), `${JSON.stringify(result, null, 2)}\n`)
const summary = [
  `C1 fixed sample checks — ${result.passed}/${result.total} passed`,
  `protocol ${fixtures.protocol_version} fixture ${fixtures.fixture_id}`,
  `fixtures.json sha256 ${fixtureSha}`,
  '',
  ...assertions.map(
    (entry) => `${entry.ok ? 'PASS' : 'FAIL'} ${entry.category} / ${entry.name}`,
  ),
]
await writeFile(join(evidenceDir, 'summary.txt'), `${summary.join('\n')}\n`)
console.log(`\n${result.passed}/${result.total} checks passed`)
console.log(`evidence: ${evidenceDir}`)

if (failed.length > 0) {
  console.error(`${failed.length} check(s) failed`)
  process.exitCode = 1
}
