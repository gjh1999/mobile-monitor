<script setup lang="ts">
import { computed } from 'vue'
import {
  CONVERSATION_KIND_LABELS,
  CONVERSATION_SEND_LABELS,
  type ConversationItemView,
} from '../sync/conversation.js'

const props = defineProps<{
  item: ConversationItemView
}>()

const roleLabels: Record<string, string> = {
  user: '用户',
  assistant: 'Codex',
  tool: '工具',
  system: '系统',
}

const roleLabel = computed(() => roleLabels[props.item.role] ?? props.item.role)
const isTool = computed(
  () => props.item.kind === 'tool_call' || props.item.kind === 'tool_result',
)
const sendLabel = computed(() =>
  props.item.sendStatus ? CONVERSATION_SEND_LABELS[props.item.sendStatus] : undefined,
)
</script>

<template>
  <li
    class="bubble"
    :class="[
      `kind-${item.kind}`,
      `role-${item.role}`,
      item.sendStatus ? `send-${item.sendStatus}` : '',
    ]"
    :data-kind="item.kind"
    :data-item-id="item.itemId"
  >
    <header class="bubble-meta">
      <span class="role">{{ roleLabel }}</span>
      <span class="kind">{{ CONVERSATION_KIND_LABELS[item.kind] }}</span>
      <span v-if="item.seq !== undefined" class="seq">#{{ item.seq }}</span>
      <span v-if="item.local" class="local">本机</span>
      <span v-if="isTool" class="readonly">只读历史 · 不执行</span>
      <span v-if="sendLabel" class="send-state" :data-send-status="item.sendStatus">
        {{ sendLabel }}
      </span>
    </header>
    <p class="content">{{ item.content }}</p>
    <p v-if="item.detail" class="detail">{{ item.detail }}</p>
  </li>
</template>

<style scoped>
.bubble {
  list-style: none;
  border: 1px solid var(--border);
  border-radius: 0.7rem;
  background: var(--panel);
  padding: 0.65rem 0.8rem;
  display: grid;
  gap: 0.35rem;
}

.bubble.role-user {
  border-left: 3px solid #1d4ed8;
}

.bubble.role-assistant {
  border-left: 3px solid #1c7c4a;
}

.bubble.kind-tool_call,
.bubble.kind-tool_result,
.bubble.kind-approval,
.bubble.kind-turn_status {
  background: var(--code-bg);
}

.bubble.send-pending {
  border-color: #f0d79a;
  background: #fff9ea;
}

.bubble.send-dispatching {
  border-color: #b6d8f5;
  background: #eef6ff;
}

.bubble.send-unknown {
  border-color: #f2b8b2;
  background: #fdf0ef;
}

.bubble.send-confirmed {
  border-color: #b9e5cb;
}

.bubble-meta {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.4rem;
  font-size: 0.72rem;
  color: var(--muted);
}

.role {
  font-weight: 700;
  color: var(--text);
}

.kind,
.seq,
.local,
.readonly,
.send-state {
  border-radius: 999px;
  padding: 0.08rem 0.45rem;
  border: 1px solid var(--border);
}

.readonly {
  color: #5b3a9e;
  border-color: #cfc0f0;
  background: #f0ebfc;
}

.send-state[data-send-status='pending'] {
  color: #8a5a00;
  border-color: #f0d79a;
  background: #fff6df;
}

.send-state[data-send-status='dispatching'] {
  color: #155e9c;
  border-color: #b6d8f5;
  background: #e4f1fd;
}

.send-state[data-send-status='unknown'] {
  color: #a12a1e;
  border-color: #f2b8b2;
  background: #fdeceb;
}

.send-state[data-send-status='confirmed'] {
  color: #1c7c4a;
  border-color: #b9e5cb;
  background: #e5f6ec;
}

.content {
  margin: 0;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  font-size: 0.86rem;
  line-height: 1.55;
}

.detail {
  margin: 0;
  font-size: 0.75rem;
  color: var(--muted);
}
</style>
