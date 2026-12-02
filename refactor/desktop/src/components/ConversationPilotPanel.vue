<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import ConversationBubble from './ConversationBubble.vue'
import type { ConversationItemView } from '../sync/conversation.js'

interface LocalStatus {
  threads: { thread_id: string; deleted: boolean }[]
  tombstones: { thread_id: string }[]
}

const status = ref<LocalStatus>()
const selected = ref('')
const items = ref<ConversationItemView[]>([])
const loading = ref(false)
const error = ref('')
let requestId = 0
const sendStatuses: Record<string, ConversationItemView['sendStatus']> = {
  pending: 'pending',
  dispatching: 'dispatching',
  unknown: 'unknown',
  confirmed: 'confirmed',
}

const threads = computed(() => {
  const entries = new Map(status.value?.threads.map(thread => [thread.thread_id, thread.deleted]))
  for (const tombstone of status.value?.tombstones ?? []) entries.set(tombstone.thread_id, true)
  return entries
})

async function read<T>(path: string): Promise<T> {
  const response = await fetch(`/local/conversations/${path}`)
  if (!response.ok) throw new Error('读取本机会话失败，请刷新重试。')
  return response.json() as Promise<T>
}

async function load(threadId?: string): Promise<void> {
  const id = ++requestId
  loading.value = true
  error.value = ''
  try {
    const next = await read<LocalStatus>('status')
    if (id !== requestId) return
    status.value = next
    const desired = threadId ?? selected.value
    selected.value = threads.value.has(desired) ? desired : (threads.value.keys().next().value ?? '')
    items.value = []
    if (!selected.value || threads.value.get(selected.value)) return
    type Row = { item_id: string; kind: ConversationItemView['kind']; role: string; content: string
      status: string; timestamp: number; local: boolean; seq: number | null }
    const { messages } = await read<{ messages: Row[] }>(
      `messages?thread=${encodeURIComponent(selected.value)}`,
    )
    if (id !== requestId) return
    items.value = messages.map(row => ({
      itemId: row.item_id, threadId: selected.value, kind: row.kind, role: row.role,
      content: row.content, status: row.status, timestamp: row.timestamp, local: row.local,
      seq: row.seq ?? undefined, readOnly: true, executesTool: false,
      sendStatus: row.local ? sendStatuses[row.status] : undefined,
    }))
  } catch {
    if (id === requestId) error.value = '读取本机会话失败，请刷新重试。'
  } finally {
    if (id === requestId) loading.value = false
  }
}

onMounted(() => void load())
</script>

<template>
  <section class="pilot" aria-labelledby="pilot-heading" :aria-busy="loading">
    <header>
      <h2 id="pilot-heading">本机会话</h2>
      <button type="button" :disabled="loading" @click="load()">刷新</button>
    </header>
    <label v-if="threads.size">
      线程
      <select :value="selected" :disabled="loading"
        @change="load(($event.target as HTMLSelectElement).value)">
        <option v-for="[id, deleted] in threads" :key="id" :value="id">
          {{ id }}{{ deleted ? '（已删除）' : '' }}
        </option>
      </select>
    </label>
    <p v-if="error" role="alert">{{ error }}</p>
    <p v-else-if="loading" role="status">正在读取会话…</p>
    <p v-else-if="!selected">本机暂无会话。</p>
    <p v-else-if="threads.get(selected)">此会话已删除。</p>
    <p v-else-if="!items.length">此会话暂无消息。</p>
    <ul v-else aria-label="消息历史">
      <ConversationBubble v-for="(item, index) in items" :key="`${item.itemId}:${index}`" :item="item" />
    </ul>
  </section>
</template>

<style scoped>
.pilot { padding: 1.25rem; border: 1px solid var(--border); border-radius: 0.7rem; background: var(--panel); }
header { display: flex; justify-content: space-between; align-items: center; gap: 1rem; }
h2 { margin: 0; font-size: 1rem; }
label { display: flex; align-items: center; gap: 0.6rem; margin-top: 1rem; }
select, button { font: inherit; color: inherit; padding: 0.35rem 0.6rem; max-width: 100%; }
select { min-width: 0; }
ul { list-style: none; padding: 0; display: grid; gap: 0.6rem; }
</style>
