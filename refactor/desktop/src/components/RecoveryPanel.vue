<script setup lang="ts">
import type { RecoveryView } from '../sync/types.js'

defineProps<{
  recovery: RecoveryView
}>()

function short(hash: string | null | undefined): string {
  if (!hash) return '—'
  return `${hash.slice(0, 12)}…`
}
</script>

<template>
  <section class="recovery-panel" aria-label="恢复与对账状态">
    <header class="panel-header">
      <h4>{{ recovery.label }}</h4>
      <span class="panel-kind">
        {{ recovery.kind === 'snapshot' ? '固定快照对账' : '应用记录恢复' }}
      </span>
    </header>
    <p class="detail">{{ recovery.detail }}</p>
    <dl class="facts">
      <div v-if="recovery.snapshotId">
        <dt>快照</dt>
        <dd>{{ recovery.snapshotId }}</dd>
      </div>
      <div v-if="recovery.snapshotSeq !== undefined">
        <dt>快照序号</dt>
        <dd>{{ recovery.snapshotSeq }}</dd>
      </div>
      <div v-if="recovery.afterSeq !== undefined">
        <dt>请求游标</dt>
        <dd>{{ recovery.afterSeq }}</dd>
      </div>
      <div>
        <dt>当前游标</dt>
        <dd>{{ recovery.cursor }}</dd>
      </div>
      <div>
        <dt>ACK</dt>
        <dd :class="recovery.ackAllowed ? 'ok' : 'blocked'">
          {{ recovery.ackAllowed ? '允许' : '已禁止' }}
        </dd>
      </div>
    </dl>
    <ul v-if="recovery.entries?.length" class="entries">
      <li v-for="entry in recovery.entries" :key="entry.path" :class="{ verified: entry.verified }">
        <span class="check" aria-hidden="true">{{ entry.verified ? '✓' : '…' }}</span>
        <span class="path">{{ entry.path }}</span>
        <span class="version">v{{ entry.version }}</span>
        <span v-if="entry.deleted" class="deleted">删除墓碑</span>
        <code v-else :title="entry.sha256 ?? ''">{{ short(entry.sha256) }}</code>
        <span class="verify-state">{{ entry.verified ? '已核对' : '待核对' }}</span>
      </li>
    </ul>
    <p v-if="recovery.newEventSeq?.length" class="new-events">
      已应用增量事件：{{ recovery.newEventSeq.join(', ') }}
    </p>
  </section>
</template>

<style scoped>
.recovery-panel {
  border: 1px solid var(--border);
  border-radius: 0.75rem;
  padding: 0.9rem 1rem;
  background: var(--panel);
}

.panel-header {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 1rem;
}

h4 {
  margin: 0;
  font-size: 0.95rem;
}

.panel-kind {
  font-size: 0.75rem;
  color: var(--muted);
}

.detail {
  margin: 0.45rem 0 0.7rem;
  color: var(--muted);
  font-size: 0.85rem;
}

.facts {
  display: flex;
  flex-wrap: wrap;
  gap: 0.5rem 1.4rem;
  margin: 0 0 0.7rem;
}

.facts div {
  display: flex;
  gap: 0.45rem;
  align-items: baseline;
}

dt {
  color: var(--muted);
  font-size: 0.76rem;
}

dd {
  margin: 0;
  font-size: 0.82rem;
  font-variant-numeric: tabular-nums;
}

.ok {
  color: #1c7c4a;
}

.blocked {
  color: #a12a1e;
}

.entries {
  list-style: none;
  margin: 0;
  padding: 0;
  display: grid;
  gap: 0.35rem;
}

.entries li {
  display: flex;
  align-items: center;
  gap: 0.6rem;
  font-size: 0.82rem;
  color: var(--muted);
}

.entries li.verified .check {
  color: #1c7c4a;
}

.path {
  color: var(--text);
  font-weight: 600;
  min-width: 2rem;
}

.deleted {
  color: #a12a1e;
}

.verify-state {
  margin-left: auto;
  font-size: 0.75rem;
}

.new-events {
  margin: 0.7rem 0 0;
  font-size: 0.8rem;
  color: var(--muted);
}
</style>
