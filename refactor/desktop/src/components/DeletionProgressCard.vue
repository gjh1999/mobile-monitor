<script setup lang="ts">
import { computed } from 'vue'
import {
  CONVERSATION_DELETION_STAGE_LABELS,
  type ConversationDeletionProgress,
  type ConversationDeletionRecord,
  type ConversationDeletionStage,
} from '../sync/conversation.js'

const props = defineProps<{
  deletion: ConversationDeletionRecord
  progress: ConversationDeletionProgress | null
}>()

const stageOrder = Object.keys(
  CONVERSATION_DELETION_STAGE_LABELS,
) as ConversationDeletionStage[]

const currentIndex = computed(() => stageOrder.indexOf(props.deletion.stage))

const devices = computed(() => props.progress?.devices ?? props.deletion.acks)

function short(hash: string | undefined): string {
  return hash ? `${hash.slice(0, 16)}…` : '—'
}
</script>

<template>
  <section class="deletion-card">
    <header>
      <div>
        <p class="eyebrow">摘要转入与跨机删除</p>
        <h3>删除 {{ deletion.threadId }}</h3>
      </div>
      <span class="stage-chip" :data-stage="deletion.stage">
        {{ CONVERSATION_DELETION_STAGE_LABELS[deletion.stage] }}
      </span>
    </header>

    <dl class="meta">
      <div>
        <dt>删除 ID</dt>
        <dd><code>{{ deletion.deletionId }}</code></dd>
      </div>
      <div>
        <dt>目标线程</dt>
        <dd><code>{{ deletion.targetThreadId }}</code> · 摘要条目 <code>{{ deletion.targetItemId }}</code></dd>
      </div>
      <div>
        <dt>摘要 SHA-256</dt>
        <dd><code :title="deletion.summarySha256">{{ short(deletion.summarySha256) }}</code></dd>
      </div>
      <div>
        <dt>服务端序号</dt>
        <dd>{{ deletion.serverSeq ?? '—' }}</dd>
      </div>
      <div>
        <dt>本机回执</dt>
        <dd :class="deletion.ackState === 'acked' ? 'ok' : 'blocked'">
          {{ deletion.ackState === 'acked' ? '已提交' : '待提交' }}
        </dd>
      </div>
    </dl>

    <ol class="stages">
      <li
        v-for="(label, index) in stageOrder"
        :key="label"
        :class="{ done: index <= currentIndex, current: index === currentIndex }"
      >
        <span class="dot" aria-hidden="true" />
        {{ label }}
      </li>
    </ol>

    <div v-if="devices.length > 0" class="device-acks">
      <h4>设备回执</h4>
      <ul>
        <li v-for="device in devices" :key="device.device_id">
          <span :class="device.acked ? 'ok' : 'blocked'">
            {{ device.acked ? '已回执' : '待回执' }}
          </span>
          <code>{{ device.device_id }}</code>
          <span v-if="device.acked_at" class="muted">
            {{ new Date(device.acked_at * 1000).toLocaleString('zh-CN', { hour12: false }) }}
          </span>
        </li>
      </ul>
    </div>

    <p v-if="deletion.error" class="error">{{ deletion.error }}</p>
  </section>
</template>

<style scoped>
.deletion-card {
  border: 1px solid #cfc0f0;
  background: #faf8ff;
  border-radius: 0.8rem;
  padding: 0.85rem 1rem;
  display: grid;
  gap: 0.7rem;
}

header {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: 0.8rem;
}

.eyebrow {
  margin: 0;
  font-size: 0.72rem;
  color: #5b3a9e;
  font-weight: 700;
  letter-spacing: 0.08em;
}

h3 {
  margin: 0.1rem 0 0;
  font-size: 0.95rem;
}

.stage-chip {
  border: 1px solid #cfc0f0;
  background: #f0ebfc;
  color: #5b3a9e;
  border-radius: 999px;
  padding: 0.2rem 0.6rem;
  font-size: 0.75rem;
  font-weight: 600;
}

.meta {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(190px, 1fr));
  gap: 0.5rem 0.9rem;
  margin: 0;
  font-size: 0.78rem;
}

.meta dt {
  color: var(--muted);
  font-size: 0.72rem;
}

.meta dd {
  margin: 0.1rem 0 0;
  overflow-wrap: anywhere;
}

.stages {
  list-style: none;
  margin: 0;
  padding: 0;
  display: grid;
  gap: 0.25rem;
  font-size: 0.78rem;
  color: var(--muted);
}

.stages li {
  display: flex;
  align-items: center;
  gap: 0.45rem;
}

.stages .dot {
  width: 0.5rem;
  height: 0.5rem;
  border-radius: 50%;
  border: 1px solid var(--border);
  background: var(--panel);
}

.stages li.done {
  color: #1c7c4a;
}

.stages li.done .dot {
  background: #1c7c4a;
  border-color: #1c7c4a;
}

.stages li.current {
  font-weight: 700;
}

.device-acks h4 {
  margin: 0 0 0.25rem;
  font-size: 0.8rem;
}

.device-acks ul {
  list-style: none;
  margin: 0;
  padding: 0;
  display: grid;
  gap: 0.2rem;
  font-size: 0.78rem;
}

.device-acks li {
  display: flex;
  gap: 0.5rem;
  align-items: center;
  flex-wrap: wrap;
}

.ok {
  color: #1c7c4a;
  font-weight: 600;
}

.blocked {
  color: #8a5a00;
  font-weight: 600;
}

.muted {
  color: var(--muted);
}

.error {
  margin: 0;
  color: #a12a1e;
  font-size: 0.78rem;
}
</style>
