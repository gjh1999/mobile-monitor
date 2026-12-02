#!/usr/bin/env node
/**
 * C2 会话同步固定样例检查。
 *
 * 由 run_checks.mjs 注册到同一份 `npm test` 证据中。所有用例只使用
 * conversationFixture.ts 的内存替身或注入的 HTTP 响应，不连接真实 A2/B2 组件。
 */

import {
  ConversationClient,
  ConversationFixtureAdapter,
  ConversationProtocolError,
  HttpTransport,
  MemoryConversationStore,
  createConversationSampleEnvironment,
  sha256Hex,
} from '../../desktop/dist-lib/sync/index.js'

const FIXED_NOW = 1795351000

function assert(condition, message) {
  if (!condition) throw new Error(message)
}

function eq(actual, expected, label) {
  const a = JSON.stringify(actual)
  const e = JSON.stringify(expected)
  if (a !== e) throw new Error(`${label}: expected ${e}, got ${a}`)
}

function ids(prefix) {
  let counter = 0
  return () => `${prefix}-${(counter += 1)}`
}

function makeClient(env, deviceId, options = {}) {
  const store = options.store ?? new MemoryConversationStore()
  const adapter = options.adapter ?? new ConversationFixtureAdapter()
  const client = new ConversationClient({
    deviceId,
    workspaceId: env.coordinator.workspaceId,
    transport: options.transport ?? env.coordinator.transportFor(deviceId),
    adapter,
    store,
    now: () => FIXED_NOW,
    idFactory: options.idFactory ?? ids(deviceId),
  })
  return { client, store, adapter }
}

async function expectProtocolError(action, code, label) {
  try {
    await action()
  } catch (error) {
    assert(
      error instanceof ConversationProtocolError,
      `${label}: expected ConversationProtocolError, got ${String(error)}`,
    )
    eq(error.code, code, `${label} error code`)
    return error
  }
  throw new Error(`${label}: expected rejection ${code}`)
}

export async function registerConversationChecks(runCheck) {
  await runCheck('conversation', 'HTTP workspace, cursor and tombstone error', async () => {
    const calls = []
    const transport = new HttpTransport({
      baseUrl: 'http://127.0.0.1/',
      token: 'fixture-token',
      fetchImpl: async (url, init) => {
        calls.push({ url: new URL(url), init })
        return url.includes('/gone/')
          ? Response.json({ error: { code: 'gone' } }, { status: 410 })
          : Response.json({})
      },
    }).conversations()
    await transport.pullEvents('workspace', 'thread/one', 3, 25)
    await transport.ackDeletion('workspace', 'thread/one', 'deletion/one')
    const [pull, ack] = calls
    eq(pull.url.pathname, '/api/v1/conversations/thread%2Fone/events', 'event route')
    eq([...pull.url.searchParams], [['workspace_id', 'workspace'], ['after_seq', '3'], ['limit', '25']], 'event query')
    eq(ack.url.pathname, '/api/v1/conversations/thread%2Fone/deletions/deletion%2Fone/ack', 'ack route')
    eq(ack.init.headers.Authorization, 'Bearer fixture-token', 'device authentication')
    eq(JSON.parse(ack.init.body), { workspace_id: 'workspace' }, 'ack body')
    await expectProtocolError(() => transport.pullEvents('workspace', 'gone', 0), 'gone', 'deleted thread')
    return 'encoded route, workspace and cursor, device bearer, HTTP 410'
  })
  /* ------------------------------------------------------------------ */
  /* 镜像、序号与去重                                                    */
  /* ------------------------------------------------------------------ */

  await runCheck('conversation','fixed sample mirror is ordered and deduped', async () => {
    const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
    const { client } = makeClient(env, 'device_A')
    await client.restore()
    const first = await client.sync()
    eq(first.status, 'synced', 'sync status')
    eq(first.applied, 6, 'initial applied events')
    const sourceEvents = client.getThreadEvents(env.sourceThreadId)
    eq(
      sourceEvents.map((event) => event.seq),
      [1, 2, 3, 4],
      'thread sequence is contiguous from 1',
    )
    eq(
      sourceEvents.map((event) => event.kind),
      ['message', 'tool_call', 'tool_result', 'message'],
      'kind order',
    )
    const second = await client.sync()
    eq(second.applied, 0, 'second sync applies nothing')
    eq(client.getThreadEvents(env.sourceThreadId).length, 4, 'no duplicate events')

    const original = sourceEvents[0]
    const replay = await env.coordinator
      .transportFor('device_A')
      .postEvent(env.coordinator.workspaceId, {
        workspace_id: original.workspace_id,
        thread_id: original.thread_id,
        source_event_id: original.source_event_id,
        turn_id: original.turn_id,
        item_id: original.item_id,
        kind: original.kind,
        role: original.role,
        content: original.content,
        status: original.status,
        timestamp: original.timestamp,
      })
    eq(replay.seq, original.seq, 'same source event keeps its sequence')
    eq(env.coordinator.counters.eventsDeduped, 1, 'same content counted as dedupe')
    await expectProtocolError(
      () =>
        env.coordinator.transportFor('device_A').postEvent(env.coordinator.workspaceId, {
          ...original,
          content: '不同内容',
        }),
      'event_id_conflict',
      'different content for same source event',
    )
    return `seq 1-4, dedupe=${env.coordinator.counters.eventsDeduped}`
  })

  /* ------------------------------------------------------------------ */
  /* 本机发送：立即气泡、持久化、离线、unknown                            */
  /* ------------------------------------------------------------------ */

  await runCheck('conversation','local bubble appears before persistence and dispatch', async () => {
    const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
    const { client, adapter } = makeClient(env, 'device_A')
    await client.restore()
    const pending = client.composeMessage('thread_main', '离线也能立即看到')
    const during = client.threadView('thread_main')
    eq(during?.items.length, 1, 'bubble exists before await')
    eq(during?.items[0].sendStatus, 'pending', 'bubble starts pending')
    eq(during?.items[0].content, '离线也能立即看到', 'bubble content')
    eq(adapter.sendCalls.length, 0, 'adapter not called while bubble first appears')

    const result = await pending
    eq(result.status, 'confirmed', 'compose resolves confirmed')
    eq(adapter.sendCalls.length, 1, 'adapter called once')
    const after = client.threadView('thread_main')
    eq(after?.items.length, 1, 'pending bubble merged, no duplicate')
    eq(after?.items[0].seq, 1, 'merged bubble carries server sequence')
    eq(after?.items[0].sendStatus, undefined, 'confirmed event has no local send status')
    eq(env.coordinator.snapshot().counters.eventsPosted, 1, 'one server event')
    return 'pending → confirmed, one bubble'
  })

  await runCheck('conversation','persistence failure retains input and skips adapter', async () => {
    const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
    const store = new MemoryConversationStore()
    store.failNextOutboxSave = true
    const { client, adapter } = makeClient(env, 'device_A', { store })
    await client.restore()
    const result = await client.composeMessage('thread_main', '输入必须留下')
    eq(result.status, 'persist-failed', 'compose status')
    eq(result.inputRetained, true, 'caller keeps the input')
    eq(result.bubbleVisible, true, 'failed bubble stays visible')
    eq(adapter.sendCalls.length, 0, 'adapter never called')
    eq(env.coordinator.snapshot().counters.eventsPosted, 0, 'no server event')
    const view = client.threadView('thread_main')
    eq(view?.items[0].sendStatus, 'pending', 'bubble remains pending')
    assert(
      String(view?.items[0].detail).includes('持久化失败'),
      'bubble explains persistence failure',
    )
    return 'input retained, adapter calls 0'
  })

  await runCheck('conversation', 'failed tombstone refresh keeps the outbox offline', async () => {
    const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
    const transport = env.coordinator.transportFor('device_A')
    let unreachable = true
    const { client, adapter } = makeClient(env, 'device_A', { transport: {
      ...transport,
      listConversations: workspace => {
        if (unreachable) throw new Error('coordinator unreachable')
        return transport.listConversations(workspace)
      },
    } })
    await client.restore()
    client.disconnect()
    await client.composeMessage(env.sourceThreadId, 'queued before reconnect')
    eq((await client.reconnect()).status, 'error', 'tombstone refresh failed')
    eq((await client.composeMessage(env.sourceThreadId, 'still offline')).status, 'pending', 'still offline')
    eq(adapter.sendCalls.length, 0, 'no sends before tombstone refresh')
    unreachable = false
    eq((await client.reconnect()).status, 'synced', 'tombstones refreshed')
    eq(adapter.sendCalls.length, 2, 'queued sends flushed once')
    return 'coordinator failure kept both messages pending'
  })

  await runCheck('conversation','offline send is pending and reconnects exactly once', async () => {
    const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
    const { client, adapter } = makeClient(env, 'device_A')
    await client.restore()
    client.disconnect()
    const result = await client.composeMessage('thread_main', 'm1')
    eq(result.status, 'pending', 'offline compose stays pending')
    eq(adapter.sendCalls.length, 0, 'offline does not call adapter')
    eq(env.coordinator.snapshot().counters.eventsPosted, 0, 'offline posts nothing')

    const reconnect = await client.reconnect()
    eq(reconnect.status, 'synced', 'reconnect sync status')
    eq(adapter.sendCalls.length, 1, 'reconnect dispatches once')
    eq(client.threadView('thread_main')?.items.length, 1, 'one bubble after reconnect')
    eq(
      client.threadView('thread_main')?.items[0].sendStatus,
      undefined,
      'bubble is confirmed after reconnect',
    )
    await client.reconnect()
    eq(adapter.sendCalls.length, 1, 'second reconnect does not resend')
    eq(env.coordinator.snapshot().counters.eventsPosted, 1, 'one server event total')
    return 'pending → 1 adapter call → 1 event'
  })

  await runCheck('conversation','unknown receipt is not resent and lookup confirms', async () => {
    const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
    const adapter = new ConversationFixtureAdapter({ mode: 'unknown' })
    const { client } = makeClient(env, 'device_A', { adapter })
    await client.restore()
    const result = await client.composeMessage('thread_main', '回执丢失的消息')
    eq(result.status, 'unknown', 'adapter receipt lost means unknown')
    eq(adapter.sendCalls.length, 1, 'adapter called once')
    eq(env.coordinator.snapshot().counters.eventsPosted, 0, 'unknown not mirrored yet')
    eq(client.getOutboxRecord(result.itemId)?.status, 'unknown', 'outbox keeps unknown')

    await client.reconnect()
    eq(adapter.sendCalls.length, 1, 'unknown is never auto-resent')
    eq(env.coordinator.snapshot().counters.eventsPosted, 0, 'still not mirrored')

    const resolved = await client.resolveUnknown(result.itemId)
    eq(resolved, 'confirmed', 'adapter lookup resolves confirmed')
    eq(adapter.sendCalls.length, 1, 'lookup does not resend')
    eq(adapter.lookupCalls, 1, 'lookup called once')
    eq(env.coordinator.snapshot().counters.eventsPosted, 1, 'confirmed event mirrored once')
    eq(client.threadView('thread_main')?.items.length, 1, 'one bubble')
    return 'unknown → lookup confirmed, sends stay 1'
  })

  await runCheck('conversation','restart during dispatch recovers unknown without resend', async () => {
    const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
    const store = new MemoryConversationStore()
    const event = {
      workspace_id: env.coordinator.workspaceId,
      thread_id: 'thread_main',
      source_event_id: 'device_A:thread_main:restart-1',
      turn_id: 'device_A:thread_main:turn-local',
      item_id: 'restart-1',
      kind: 'message',
      role: 'user',
      content: '调用过程中退出',
      status: 'completed',
      timestamp: FIXED_NOW,
    }
    await store.saveOutbox({
      itemId: 'restart-1',
      threadId: 'thread_main',
      event,
      status: 'dispatching',
      persisted: true,
      posted: false,
      delivery: 'queued',
      createdAt: FIXED_NOW,
      updatedAt: FIXED_NOW,
    })
    const adapter = new ConversationFixtureAdapter({ mode: 'confirm' })
    const { client } = makeClient(env, 'device_A', { store, adapter })
    await client.restore()
    eq(client.getOutboxRecord('restart-1')?.status, 'unknown', 'dispatching restored as unknown')
    eq(adapter.sendCalls.length, 0, 'restore never calls adapter')
    await client.sync()
    eq(adapter.sendCalls.length, 0, 'sync does not resend unknown')
    eq(client.getOutboxRecord('restart-1')?.status, 'unknown', 'unknown persists')
    return 'dispatching → unknown, adapter calls 0'
  })

  /* ------------------------------------------------------------------ */
  /* 只读历史                                                            */
  /* ------------------------------------------------------------------ */

  await runCheck('conversation','history replay is read-only and never executes tools', async () => {
    const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
    const { client, adapter } = makeClient(env, 'device_B')
    await client.restore()
    await client.sync()
    const before = env.coordinator.snapshot().counters
    const history = client.renderReadOnlyHistory(env.sourceThreadId)
    eq(history.length, 4, 'four history items')
    eq(history.find((item) => item.kind === 'tool_call')?.executesTool, false, 'tool call read-only')
    eq(history.find((item) => item.kind === 'tool_result')?.executesTool, false, 'tool result read-only')
    assert(
      history.every((item) => item.readOnly === true && item.executesTool === false),
      'every history item is read-only',
    )
    const second = client.renderReadOnlyHistory(env.sourceThreadId)
    eq(second.map((item) => item.itemId), history.map((item) => item.itemId), 'replay is stable')
    await client.sync()
    eq(adapter.sendCalls.length, 0, 'history replay never calls adapter')
    eq(env.coordinator.snapshot().counters.eventsPosted, before.eventsPosted, 'replay posts nothing')
    return '4 items, executesTool=false, adapter calls 0'
  })

  /* ------------------------------------------------------------------ */
  /* 摘要与删除                                                          */
  /* ------------------------------------------------------------------ */

  await runCheck('conversation','summary hash and target event must verify before deletion', async () => {
    const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
    const { client } = makeClient(env, 'device_A')
    await client.restore()
    await client.sync()

    await expectProtocolError(
      () =>
        client.beginDeletion({
          sourceThreadId: env.sourceThreadId,
          targetThreadId: env.targetThreadId,
          targetItemId: env.summaryItemId,
          summaryMarkdown: '不是目标线程里的摘要',
          deletionId: 'del-bad',
        }),
      'target_summary_unconfirmed',
      'tampered summary',
    )
    eq(env.coordinator.snapshot().tombstones.length, 0, 'no tombstone on mismatch')
    await client.sync()
    eq(
      client.threadView(env.sourceThreadId)?.deleted,
      false,
      'failed deletion does not clear the source thread',
    )
    eq(client.getDeletion('del-bad')?.ackState, 'pending', 'unregistered deletion cannot ack')

    const store = new MemoryConversationStore()
    store.failSummaryVerify = true
    const { client: failing } = makeClient(env, 'device_A', { store, idFactory: ids('failing') })
    await failing.restore()
    await failing.sync()
    await expectProtocolError(
      () =>
        failing.beginDeletion({
          sourceThreadId: env.sourceThreadId,
          targetThreadId: env.targetThreadId,
          targetItemId: env.summaryItemId,
          summaryMarkdown: env.summaryMarkdown,
          deletionId: 'del-verify-fail',
        }),
      'summary_verify_failed',
      'isolated summary hash mismatch',
    )
    eq(env.coordinator.snapshot().tombstones.length, 0, 'no tombstone after verify failure')

    const deleted = await client.beginDeletion({
      sourceThreadId: env.sourceThreadId,
      targetThreadId: env.targetThreadId,
      targetItemId: env.summaryItemId,
      summaryMarkdown: env.summaryMarkdown,
      deletionId: 'del-1',
    })
    eq(deleted.stage, 'acknowledged', 'deletion acknowledged after cleanup')
    eq(deleted.ackState, 'acked', 'local ack stored')
    eq(env.coordinator.snapshot().tombstones.length, 1, 'one tombstone')
    eq(client.threadView(env.sourceThreadId)?.deleted, true, 'source thread marked deleted')
    eq(client.threadView(env.sourceThreadId)?.items.length, 0, 'source projection cleared')
    eq(
      await sha256Hex(env.summaryMarkdown),
      env.summarySha256,
      'summary sha256 matches target event hash',
    )
    return `deletion ${deleted.deletionId} stage=${deleted.stage}`
  })

  await runCheck('conversation','offline device applies tombstone before replay', async () => {
    const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
    const bStore = new MemoryConversationStore()
    const b = makeClient(env, 'device_B', { store: bStore })
    await b.client.restore()
    await b.client.sync()
    eq(b.client.threadView(env.sourceThreadId)?.items.length, 4, 'B cached t1 before outage')

    b.client.disconnect()
    const pendingWhileOffline = await b.client.composeMessage(env.sourceThreadId, '离线待传不应复活')
    eq(pendingWhileOffline.status, 'pending', 'B pending send while offline')
    eq(bStore.outbox.size, 1, 'B outbox has the offline message')

    const a = makeClient(env, 'device_A')
    await a.client.restore()
    await a.client.sync()
    const deleted = await a.client.beginDeletion({
      sourceThreadId: env.sourceThreadId,
      targetThreadId: env.targetThreadId,
      targetItemId: env.summaryItemId,
      summaryMarkdown: env.summaryMarkdown,
      deletionId: 'del-1',
    })
    eq(deleted.stage, 'acknowledged', 'A deletion acknowledged')
    eq(b.client.threadView(env.sourceThreadId)?.deleted, false, 'B is still offline and stale')

    await expectProtocolError(
      () =>
        env.coordinator.transportFor('device_B').postEvent(env.coordinator.workspaceId, {
          workspace_id: env.coordinator.workspaceId,
          thread_id: env.sourceThreadId,
          source_event_id: 'device_B:t1:late',
          turn_id: 'device_B:t1:late-turn',
          item_id: 'late-item',
          kind: 'message',
          role: 'user',
          content: '迟到消息',
          status: 'completed',
          timestamp: FIXED_NOW,
        }),
      'thread_deleted',
      'late event after deletion',
    )
    eq(env.coordinator.snapshot().counters.lateEventsRejected, 1, 'late event rejected with 410')
    await expectProtocolError(
      () =>
        env.coordinator
          .transportFor('device_B')
          .pullEvents(env.coordinator.workspaceId, env.sourceThreadId, 0),
      'thread_deleted',
      'pull on deleted thread',
    )

    const reconnect = await b.client.reconnect()
    eq(reconnect.tombstones, 1, 'B applies one tombstone')
    eq(reconnect.status, 'synced', 'B reconnect status')
    eq(b.client.snapshot().syncOrder[0], `tombstone:${env.sourceThreadId}`, 'tombstone before replay')
    eq(b.client.threadView(env.sourceThreadId)?.deleted, true, 'B t1 deleted')
    eq(b.client.threadView(env.sourceThreadId)?.items.length, 0, 'B t1 projection cleared')
    eq(bStore.outbox.size, 0, 'B pending item for deleted thread is cleared')
    eq(b.client.getDeletion('del-1')?.ackState, 'acked', 'B ack sent after local cleanup')
    const targetView = b.client.threadView(env.targetThreadId)
    eq(targetView?.items.length, 2, 'B restored target thread')
    const summaryItem = targetView?.items.find((item) => item.itemId === env.summaryItemId)
    eq(await sha256Hex(summaryItem.content), env.summarySha256, 'B sees target summary hash')

    const restartedStore = bStore
    const restarted = makeClient(env, 'device_B', { store: restartedStore })
    await restarted.client.restore()
    await restarted.client.sync()
    eq(restarted.client.threadView(env.sourceThreadId)?.deleted, true, 'restart keeps t1 deleted')
    eq(restarted.client.getThreadEvents(env.sourceThreadId).length, 0, 'restart does not revive t1')
    eq(restarted.client.threadView(env.targetThreadId)?.items.length, 2, 'summary survives restart')

    const progress = await a.client.queryDeletionProgress('del-1')
    const bProgress = progress?.devices.find((device) => device.device_id === 'device_B')
    eq(bProgress?.acked, true, 'B ack visible in deletion progress')
    return 'tombstone before replay; B ack queryable; restart stays deleted'
  })

  await runCheck('conversation','deletion retry is idempotent and parameter changes conflict', async () => {
    const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
    const a = makeClient(env, 'device_A')
    await a.client.restore()
    await a.client.sync()
    const first = await a.client.beginDeletion({
      sourceThreadId: env.sourceThreadId,
      targetThreadId: env.targetThreadId,
      targetItemId: env.summaryItemId,
      summaryMarkdown: env.summaryMarkdown,
      deletionId: 'del-1',
    })
    eq(first.serverSeq, 1, 'first deletion seq')
    const retry = await a.client.beginDeletion({
      sourceThreadId: env.sourceThreadId,
      targetThreadId: env.targetThreadId,
      targetItemId: env.summaryItemId,
      summaryMarkdown: env.summaryMarkdown,
      deletionId: 'del-1',
    })
    eq(retry.serverSeq, 1, 'retry returns original seq')
    eq(env.coordinator.snapshot().counters.deletionsRegistered, 1, 'one deletion registered')
    eq(env.coordinator.snapshot().tombstones.length, 1, 'one tombstone')

    await expectProtocolError(
      () =>
        env.coordinator.transportFor('device_A').requestDeletion(
          env.coordinator.workspaceId,
          env.sourceThreadId,
          {
            workspace_id: env.coordinator.workspaceId,
            deletion_id: 'del-1',
            summary_sha256: '0'.repeat(64),
            target_thread_id: env.targetThreadId,
            target_item_id: env.summaryItemId,
          },
        ),
      'deletion_id_conflict',
      'same deletion id with different summary',
    )

    await a.client.ackDeletion('del-1')
    await a.client.ackDeletion('del-1')
    eq(env.coordinator.snapshot().counters.deletionAcks, 1, 'repeat ack is idempotent per device')
    const progress = await a.client.queryDeletionProgress('del-1')
    eq(progress?.devices.length, 2, 'progress lists both devices')
    return 'retry same seq; changed hash rejected; ack idempotent'
  })
}
