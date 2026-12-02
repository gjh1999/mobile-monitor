/**
 * 参数化双客户端入口的自测代理。
 *
 * 用 ClientSession + FixtureCoordinator 在回环地址假冒 A1 的本机代理契约，
 * 只用于验证 run_dual_client_acceptance.mjs --agent-a/--agent-b 的管线。
 * 它不是 A1 Rust 客户端，也不代表真实联调已经完成。
 */

import { createServer } from 'node:http'
import { ClientSession } from '../../desktop/dist-lib/sync/index.js'
import { FixtureCoordinator } from './fixture-coordinator.mjs'

const decoder = new TextDecoder()

function encodeBase64(bytes) {
  return Buffer.from(bytes).toString('base64')
}

function decodeBase64(value) {
  return new Uint8Array(Buffer.from(value, 'base64'))
}

async function readJson(request) {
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

function stateOf(session, projectDir) {
  const state = session.snapshot()
  return {
    device_id: state.deviceId,
    workspace_id: state.workspaceId,
    project_dir: projectDir,
    branch: state.branch,
    phase: state.phase,
    cursor: state.cursor,
    head_seq: state.headSeq,
    pending: state.pending,
    conflicts: state.conflicts.map((conflict) => ({
      conflict_id: conflict.conflictId,
      path: conflict.path,
      status: conflict.status,
    })),
    lease: state.lease
      ? {
          lease_id: state.lease.lease_id,
          fencing_token: state.lease.fencing_token,
          expires_at: state.lease.expires_at,
        }
      : null,
    offline: state.offline,
    last_error: state.lastError ?? null,
  }
}

async function startFakeAgent(session, projectDir) {
  const server = createServer(async (request, response) => {
    try {
      const url = new URL(request.url, 'http://127.0.0.1')
      const route = `${request.method} ${url.pathname}`

      if (route === 'GET /state') {
        return sendJson(response, 200, stateOf(session, projectDir))
      }

      if (route === 'POST /file') {
        const body = await readJson(request)
        const result = await session.saveFile(body.path, decodeBase64(body.content_base64))
        return sendJson(response, 200, {
          sha256: result.sha256,
          size: session.getLocalFile(body.path)?.bytes.byteLength ?? 0,
          phase: result.phase,
          cursor: session.cursor,
        })
      }

      if (route === 'GET /file') {
        const path = url.searchParams.get('path')
        const file = path ? session.getLocalFile(path) : undefined
        if (!file) return sendJson(response, 404, { error: 'file_not_found', path })
        return sendJson(response, 200, {
          path,
          content_base64: encodeBase64(file.bytes),
          sha256: file.sha256,
          size: file.bytes.byteLength,
        })
      }

      if (route === 'POST /sync') {
        const started = performance.now()
        const pull = await session.pullAndApply()
        return sendJson(response, 200, {
          status: pull.status,
          applied: pull.applied,
          conflicts: pull.conflicts,
          cursor: session.cursor,
          head_seq: session.headSeq,
          phase: session.snapshot().phase,
          elapsed_ms: Math.round(performance.now() - started),
        })
      }

      if (route === 'POST /disconnect') {
        session.disconnect()
        return sendJson(response, 200, stateOf(session, projectDir))
      }

      if (route === 'POST /reconnect') {
        const pull = await session.reconnect()
        return sendJson(response, 200, {
          status: pull?.status ?? 'reconnected',
          applied: pull?.applied ?? 0,
          conflicts: pull?.conflicts ?? 0,
          cursor: session.cursor,
          head_seq: session.headSeq,
          phase: session.snapshot().phase,
        })
      }

      if (route === 'POST /schedule') {
        const body = await readJson(request)
        session.setPolicy(body.policy)
        const decision = session.scheduleDecision()
        return sendJson(response, 200, {
          policy: session.policy,
          next_due_at: decision.dueAt,
          phase: session.snapshot().phase,
        })
      }

      if (route === 'POST /enter') {
        session.enterProject()
        return sendJson(response, 200, stateOf(session, projectDir))
      }

      if (route === 'POST /manual-merge') {
        const started = performance.now()
        session.requestManualMerge()
        const flush = await session.flushPending()
        return sendJson(response, 200, {
          status: flush.status,
          applied: 0,
          conflicts: 0,
          cursor: session.cursor,
          head_seq: session.headSeq,
          phase: session.snapshot().phase,
          submitted: flush.submitted.length,
          elapsed_ms: Math.round(performance.now() - started),
        })
      }

      if (route === 'POST /lease/acquire') {
        await session.acquireLease()
        return sendJson(response, 200, stateOf(session, projectDir))
      }

      if (route === 'POST /resolve') {
        const body = await readJson(request)
        const mergedText =
          body.merged_text_base64 === undefined
            ? undefined
            : decoder.decode(decodeBase64(body.merged_text_base64))
        const result = await session.resolveConflict(body.conflict_id, body.action, {
          ...(mergedText !== undefined ? { mergedText } : {}),
        })
        return sendJson(response, 200, {
          conflict_id: result.conflict.conflictId,
          status: result.conflict.status,
          cursor: session.cursor,
          phase: session.snapshot().phase,
          submitted: result.operation ? 1 : 0,
        })
      }

      return sendJson(response, 404, { error: 'route_not_found', route })
    } catch (error) {
      return sendJson(response, 500, { error: String(error?.stack ?? error) })
    }
  })

  await new Promise((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', resolve)
  })
  const address = server.address()
  const url = `http://127.0.0.1:${address.port}`
  return {
    url,
    close: () =>
      new Promise((resolve, reject) =>
        server.close((error) => (error ? reject(error) : resolve())),
      ),
  }
}

export async function createFakeAgentPair(fixtures) {
  const clock = { value: fixtures.timeline.t0 + 10 }
  const now = () => clock.value
  const coordinator = new FixtureCoordinator(fixtures, { now })
  const workspaceId = fixtures.workspace.workspace_id
  const branch = fixtures.workspace.branch
  const initialFiles = {
    p: { text: fixtures.contents.v7.text, sha256: fixtures.contents.v7.sha256 },
  }
  const initialApplied = {
    p: { version: 7, sha256: fixtures.contents.v7.sha256, deleted: false },
  }

  const sessionA = new ClientSession({
    deviceId: 'device_A',
    workspaceId,
    branch,
    transport: coordinator.transportFor('device_A'),
    policy: 'high',
    now,
    operationPrefix: 'fakeA',
  })
  const sessionB = new ClientSession({
    deviceId: 'device_B',
    workspaceId,
    branch,
    transport: coordinator.transportFor('device_B'),
    policy: 'high',
    now,
    operationPrefix: 'fakeB',
  })
  await sessionA.initialize({
    cursor: fixtures.initial.b_last_ack_seq,
    headSeq: fixtures.initial.head_seq,
    files: initialFiles,
    applied: initialApplied,
    lease: { ...fixtures.initial.lease },
  })
  await sessionB.initialize({
    cursor: fixtures.initial.b_last_ack_seq,
    headSeq: fixtures.initial.head_seq,
    files: initialFiles,
    applied: initialApplied,
    lease: null,
  })

  const agentA = await startFakeAgent(sessionA, 'C:/isolated/A')
  const agentB = await startFakeAgent(sessionB, 'C:/isolated/B')
  return {
    agentAUrl: agentA.url,
    agentBUrl: agentB.url,
    clock,
    coordinator,
    close: async () => {
      await agentA.close()
      await agentB.close()
    },
  }
}
