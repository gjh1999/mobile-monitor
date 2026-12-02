#!/usr/bin/env node
/**
 * C2 同协议双客户端会话验收（固定样例替身）。
 *
 * 由 run_dual_client_acceptance.mjs 的夹具模式调用。检查：
 * 发消息立即显示、重连去重、旧工具不执行、B 离线删除后旧会话不复活。
 * 真实 A2 Rust outbox 与 B2 Go 服务就绪后，用相同场景改接真实组件复跑。
 */

import {
  ConversationClient,
  ConversationFixtureAdapter,
  ConversationProtocolError,
  MemoryConversationStore,
  createConversationSampleEnvironment,
  sha256Hex,
} from '../../desktop/dist-lib/sync/index.js'

const FIXED_NOW = 1795352000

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
    transport: env.coordinator.transportFor(deviceId),
    adapter,
    store,
    now: () => FIXED_NOW,
    idFactory: options.idFactory ?? ids(deviceId),
  })
  return { client, store, adapter }
}

async function captureProtocolError(action) {
  try {
    await action()
    return null
  } catch (error) {
    if (error instanceof ConversationProtocolError) return error
    return { code: 'unexpected', message: String(error) }
  }
}

export async function runConversationScenarios({ runScenario, timeline }) {
  const scenarios = []

  scenarios.push(
    await runScenario('conversation-offline-send-immediate', timeline, async (ctx) => {
      const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
      const a = makeClient(env, 'device_A')
      await a.client.restore()
      a.client.disconnect()
      ctx.note('A.compose', 'offline m1')
      const pending = a.client.composeMessage('thread_main', 'm1')
      const during = a.client.threadView('thread_main')
      ctx.record('bubble visible before await', 1, during?.items.length)
      ctx.record('bubble pending immediately', 'pending', during?.items[0]?.sendStatus)
      ctx.record('adapter not called while offline', 0, a.adapter.sendCalls.length)
      const composed = await pending
      ctx.record('compose status', 'pending', composed.status)
      ctx.record('input not retained after persist', false, composed.inputRetained)
      ctx.record('server event count offline', 0, env.coordinator.snapshot().counters.eventsPosted)
      ctx.metrics.offline_item_id = composed.itemId

      // 进程重启：outbox 仍在，气泡仍可见，且不自动重发。
      const restarted = makeClient(env, 'device_A', {
        store: a.store,
        idFactory: ids('device_A-restart'),
      })
      await restarted.client.restore()
      ctx.note('A.restart', 'restore pending outbox')
      const restoredView = restarted.client.threadView('thread_main')
      ctx.record('restart keeps bubble', 1, restoredView?.items.length)
      ctx.record('restart keeps pending', 'pending', restoredView?.items[0]?.sendStatus)
      ctx.record('restart does not call adapter', 0, restarted.adapter.sendCalls.length)

      ctx.note('A.reconnect', 'flush exactly once')
      await restarted.client.reconnect()
      ctx.record('adapter calls after reconnect', 1, restarted.adapter.sendCalls.length)
      ctx.record(
        'server events after reconnect',
        1,
        env.coordinator.snapshot().counters.eventsPosted,
      )
      ctx.record('one bubble after reconnect', 1, restarted.client.threadView('thread_main')?.items.length)
      ctx.record(
        'bubble confirmed after reconnect',
        undefined,
        restarted.client.threadView('thread_main')?.items[0]?.sendStatus,
      )
      await restarted.client.reconnect()
      ctx.record('second reconnect does not resend', 1, restarted.adapter.sendCalls.length)

      const b = makeClient(env, 'device_B')
      await b.client.restore()
      await b.client.sync()
      const bItems = b.client.threadView('thread_main')?.items ?? []
      ctx.record('B sees m1 once', 1, bItems.length)
      ctx.record('B sees m1 content', 'm1', bItems[0]?.content)
      ctx.record(
        'same source event is not duplicated on server',
        1,
        env.coordinator.snapshot().counters.eventsPosted,
      )
    }),
  )

  scenarios.push(
    await runScenario('conversation-reconnect-dedupe', timeline, async (ctx) => {
      const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
      const a = makeClient(env, 'device_A')
      await a.client.restore()
      ctx.note('A.send', 'm2 online')
      const sent = await a.client.composeMessage('thread_main', 'm2')
      ctx.record('A confirmed', 'confirmed', sent.status)
      const event = a.client.getThreadEvents('thread_main')[0]
      ctx.record('one server event', 1, a.client.getThreadEvents('thread_main').length)

      const b = makeClient(env, 'device_B')
      await b.client.restore()
      const first = await b.client.sync()
      ctx.record('B applied all events once', 7, first.applied)
      const second = await b.client.sync()
      ctx.record('B second sync applies nothing', 0, second.applied)
      ctx.record('B displays once', 1, b.client.threadView('thread_main')?.items.length)

      // 重复提交同一来源事件，服务端返回原序号；重连后 B 仍只显示一次。
      ctx.note('A.replay', 'same source_event_id twice')
      const replay = await env.coordinator
        .transportFor('device_A')
        .postEvent(env.coordinator.workspaceId, {
          workspace_id: event.workspace_id,
          thread_id: event.thread_id,
          source_event_id: event.source_event_id,
          turn_id: event.turn_id,
          item_id: event.item_id,
          kind: event.kind,
          role: event.role,
          content: event.content,
          status: event.status,
          timestamp: event.timestamp,
        })
      ctx.record('replay keeps original seq', event.seq, replay.seq)
      await b.client.reconnect()
      ctx.record('B still displays once after replay', 1, b.client.threadView('thread_main')?.items.length)
      ctx.record(
        'server dedupe counted',
        1,
        env.coordinator.snapshot().counters.eventsDeduped,
      )
      ctx.record('A still displays once', 1, a.client.threadView('thread_main')?.items.length)
    }),
  )

  scenarios.push(
    await runScenario('conversation-history-read-only', timeline, async (ctx) => {
      const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
      const b = makeClient(env, 'device_B')
      await b.client.restore()
      await b.client.sync()
      const items = b.client.renderReadOnlyHistory(env.sourceThreadId)
      ctx.record('history item count', 4, items.length)
      ctx.record(
        'tool call kinds',
        ['message', 'tool_call', 'tool_result', 'message'],
        items.map((item) => item.kind),
      )
      ctx.recordTrue(
        'all history items read-only',
        items.every((item) => item.readOnly === true),
      )
      ctx.recordTrue(
        'no tool execution side effect',
        items.every((item) => item.executesTool === false),
      )
      ctx.record('adapter calls during replay', 0, b.adapter.sendCalls.length)
      ctx.note('B.replay', 'render history twice and sync again')
      const again = b.client.renderReadOnlyHistory(env.sourceThreadId)
      ctx.record(
        'replay item ids stable',
        items.map((item) => item.itemId),
        again.map((item) => item.itemId),
      )
      await b.client.reconnect()
      ctx.record('adapter calls after reconnect replay', 0, b.adapter.sendCalls.length)
      ctx.record(
        'server events unchanged by replay',
        0,
        env.coordinator.snapshot().counters.eventsPosted,
      )
      ctx.record('history still one copy', 4, b.client.getThreadEvents(env.sourceThreadId).length)
    }),
  )

  scenarios.push(
    await runScenario('conversation-unknown-outcome', timeline, async (ctx) => {
      const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
      const adapter = new ConversationFixtureAdapter({ mode: 'unknown' })
      const a = makeClient(env, 'device_A', { adapter })
      await a.client.restore()
      ctx.note('A.send', 'adapter receipt lost')
      const sent = await a.client.composeMessage('thread_main', '结果未确认')
      ctx.record('compose status', 'unknown', sent.status)
      ctx.record('adapter called once', 1, adapter.sendCalls.length)
      ctx.record('server event not posted', 0, env.coordinator.snapshot().counters.eventsPosted)
      await a.client.reconnect()
      ctx.record('reconnect does not resend unknown', 1, adapter.sendCalls.length)
      ctx.note('A.resolve', 'query adapter receipt')
      const resolved = await a.client.resolveUnknown(sent.itemId)
      ctx.record('lookup resolves confirmed', 'confirmed', resolved)
      ctx.record('adapter still called once', 1, adapter.sendCalls.length)
      ctx.record(
        'confirmed event posted once',
        1,
        env.coordinator.snapshot().counters.eventsPosted,
      )
      const b = makeClient(env, 'device_B')
      await b.client.restore()
      await b.client.sync()
      ctx.record('B displays once', 1, b.client.threadView('thread_main')?.items.length)
      ctx.record('A displays once', 1, a.client.threadView('thread_main')?.items.length)
    }),
  )

  scenarios.push(
    await runScenario('conversation-offline-deletion', timeline, async (ctx) => {
      const env = await createConversationSampleEnvironment({ now: () => FIXED_NOW })
      const b = makeClient(env, 'device_B')
      await b.client.restore()
      await b.client.sync()
      ctx.record('B cached source thread', 4, b.client.threadView(env.sourceThreadId)?.items.length)
      b.client.disconnect()
      ctx.note('B.offline', 'compose pending item to t1')
      const pending = await b.client.composeMessage(env.sourceThreadId, '离线待传')
      ctx.record('B pending item', 'pending', pending.status)
      ctx.record('B outbox has item', 1, b.store.outbox.size)

      const a = makeClient(env, 'device_A')
      await a.client.restore()
      await a.client.sync()
      ctx.note('A.deletion', 'summary into t2, delete t1')
      const deleted = await a.client.beginDeletion({
        sourceThreadId: env.sourceThreadId,
        targetThreadId: env.targetThreadId,
        targetItemId: env.summaryItemId,
        summaryMarkdown: env.summaryMarkdown,
        deletionId: 'del-1',
      })
      ctx.record('A deletion stage', 'acknowledged', deleted.stage)
      ctx.record('server tombstone count', 1, env.coordinator.snapshot().tombstones.length)
      ctx.record('B still stale while offline', false, b.client.threadView(env.sourceThreadId)?.deleted)
      const late = await captureProtocolError(() =>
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
      )
      ctx.record('late event rejected', 'thread_deleted', late?.code)
      ctx.record(
        'late event counter',
        1,
        env.coordinator.snapshot().counters.lateEventsRejected,
      )

      ctx.note('B.reconnect', 'tombstone first, then target replay')
      const reconnect = await b.client.reconnect()
      ctx.record('B applied tombstone', 1, reconnect.tombstones)
      ctx.record('B sync order head', `tombstone:${env.sourceThreadId}`, b.client.snapshot().syncOrder[0])
      ctx.record('B source thread deleted', true, b.client.threadView(env.sourceThreadId)?.deleted)
      ctx.record('B source projection empty', 0, b.client.threadView(env.sourceThreadId)?.items.length)
      ctx.record('B pending item cleared', 0, b.store.outbox.size)
      ctx.record('B ack after cleanup', 'acked', b.client.getDeletion('del-1')?.ackState)
      const targetItems = b.client.threadView(env.targetThreadId)?.items ?? []
      const summary = targetItems.find((item) => item.itemId === env.summaryItemId)
      ctx.record('target summary visible', true, Boolean(summary))
      ctx.record('target summary hash', env.summarySha256, await sha256Hex(summary?.content ?? ''))

      ctx.note('B.restart', 'tombstone survives restart')
      const restarted = makeClient(env, 'device_B', { store: b.store })
      await restarted.client.restore()
      await restarted.client.sync()
      ctx.record(
        'restart keeps source deleted',
        true,
        restarted.client.threadView(env.sourceThreadId)?.deleted,
      )
      ctx.record(
        'restart does not revive events',
        0,
        restarted.client.getThreadEvents(env.sourceThreadId).length,
      )
      ctx.record(
        'restart keeps target summary',
        2,
        restarted.client.threadView(env.targetThreadId)?.items.length,
      )

      const progress = await a.client.queryDeletionProgress('del-1')
      const deviceA = progress?.devices.find((device) => device.device_id === 'device_A')
      const deviceB = progress?.devices.find((device) => device.device_id === 'device_B')
      ctx.record('A ack visible', true, deviceA?.acked)
      ctx.record('B ack visible', true, deviceB?.acked)
      ctx.record(
        'server still lists one tombstone',
        1,
        env.coordinator.snapshot().tombstones.length,
      )
    }),
  )

  return {
    scenarios,
    finalHashes: {
      conversation_last_scenario: scenarios.at(-1)?.name ?? null,
    },
  }
}
