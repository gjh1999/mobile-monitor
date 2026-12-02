<script setup lang="ts">
import { computed, ref } from 'vue'
import { conflictActionLabel } from '../sync/conflict.js'
import type { ConflictAction, ConflictRecord } from '../sync/types.js'

const props = defineProps<{
  conflict: ConflictRecord
  disabled?: boolean
}>()

const emit = defineEmits<{
  resolve: [action: ConflictAction, mergedText?: string]
}>()

const showMerge = ref(false)
const mergedText = ref(props.conflict.local.text ?? '')

const open = computed(() => props.conflict.status === 'open')
const remoteDeleted = computed(() => props.conflict.remote.deleted)
const localDeleted = computed(() => props.conflict.local.deleted)

function full(hash: string | null): string {
  return hash ?? '—'
}

function short(hash: string | null): string {
  return hash ? `${hash.slice(0, 12)}…` : '—'
}

function submit(action: ConflictAction): void {
  if (action === 'merge') {
    emit('resolve', action, mergedText.value)
    return
  }
  emit('resolve', action)
}

function startMerge(): void {
  showMerge.value = true
}
</script>

<template>
  <article class="conflict-card" :class="{ resolved: !open }">
    <header>
      <div>
        <h3>{{ conflict.path }}</h3>
        <p class="conflict-id">{{ conflict.conflictId }}</p>
      </div>
      <span class="state">{{ open ? '待解决' : '已解决' }}</span>
    </header>

    <p class="copy-note">
      本地内容另存为冲突副本 <code>{{ conflict.copyPath }}</code>，不参与自动上传。
    </p>

    <div class="sides">
      <section class="side local" aria-label="本机内容">
        <h4>本机 · {{ conflict.local.deviceId ?? '本机' }}</h4>
        <p v-if="conflict.local.deleted" class="deleted">本机已删除</p>
        <template v-else>
          <dl>
            <div><dt>SHA-256</dt><dd><code :title="full(conflict.local.sha256)">{{ short(conflict.local.sha256) }}</code></dd></div>
            <div><dt>大小</dt><dd>{{ conflict.local.size }} 字节</dd></div>
            <div v-if="conflict.local.version !== undefined"><dt>基线版本</dt><dd>{{ conflict.local.version }}</dd></div>
          </dl>
          <pre v-if="conflict.local.text !== undefined">{{ conflict.local.text }}</pre>
        </template>
      </section>

      <section class="side remote" aria-label="远端内容">
        <h4>远端 · {{ conflict.remote.deviceId ?? '其他设备' }}</h4>
        <p v-if="conflict.remote.deleted" class="deleted">
          远端已删除（墓碑版本 {{ conflict.remote.version }}）
        </p>
        <template v-else>
          <dl>
            <div><dt>SHA-256</dt><dd><code :title="full(conflict.remote.sha256)">{{ short(conflict.remote.sha256) }}</code></dd></div>
            <div><dt>大小</dt><dd>{{ conflict.remote.size }} 字节</dd></div>
            <div v-if="conflict.remote.version !== undefined"><dt>远端版本</dt><dd>{{ conflict.remote.version }}</dd></div>
          </dl>
          <pre v-if="conflict.remote.text !== undefined">{{ conflict.remote.text }}</pre>
        </template>
      </section>
    </div>

    <p v-if="conflict.note" class="note">{{ conflict.note }}</p>

    <div v-if="open" class="actions">
      <button
        type="button"
        class="primary"
        :disabled="disabled || localDeleted"
        @click="submit('keep-local')"
      >
        保留本机
      </button>
      <button type="button" :disabled="disabled" @click="submit('keep-remote')">
        {{ remoteDeleted ? '接受远端删除' : '采用远端' }}
      </button>
      <button
        type="button"
        :disabled="disabled || localDeleted || remoteDeleted"
        @click="startMerge"
      >
        合并后提交
      </button>
      <button
        v-if="remoteDeleted"
        type="button"
        class="danger"
        :disabled="disabled"
        @click="submit('accept-delete')"
      >
        接受删除
      </button>
    </div>

    <div v-if="open && showMerge" class="merge-editor">
      <label :for="`merge-${conflict.conflictId}`">合并后的内容</label>
      <textarea
        :id="`merge-${conflict.conflictId}`"
        v-model="mergedText"
        rows="8"
        spellcheck="false"
      />
      <div class="actions">
        <button type="button" class="primary" :disabled="disabled" @click="submit('merge')">
          提交合并
        </button>
        <button type="button" :disabled="disabled" @click="showMerge = false">取消</button>
      </div>
    </div>

    <p v-if="!open && conflict.resolution" class="resolution">
      已通过「{{ conflictActionLabel(conflict.resolution.action) }}」解决；
      结果哈希 <code>{{ short(conflict.resolution.resultingSha256 ?? null) }}</code>；
      基线版本 {{ conflict.resolution.baseVersion ?? conflict.remoteVersion }}。
      <span v-if="conflict.resolution.operationId">
        新操作 ID <code>{{ conflict.resolution.operationId }}</code>。
      </span>
    </p>
  </article>
</template>

<style scoped>
.conflict-card {
  border: 1px solid #f0c9a8;
  border-radius: 0.85rem;
  padding: 1rem;
  background: #fffaf5;
}

.conflict-card.resolved {
  border-color: var(--border);
  background: var(--panel);
}

header {
  display: flex;
  justify-content: space-between;
  gap: 1rem;
}

h3 {
  margin: 0;
  font-size: 1rem;
}

.conflict-id {
  margin: 0.2rem 0 0;
  font-size: 0.72rem;
  color: var(--muted);
  word-break: break-all;
}

.state {
  font-size: 0.78rem;
  font-weight: 600;
  color: #93330a;
}

.copy-note {
  margin: 0.6rem 0;
  font-size: 0.8rem;
  color: var(--muted);
}

.sides {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(260px, 1fr));
  gap: 0.8rem;
}

.side {
  border: 1px solid var(--border);
  border-radius: 0.65rem;
  padding: 0.7rem 0.8rem;
  background: var(--panel);
  min-width: 0;
}

.side h4 {
  margin: 0 0 0.5rem;
  font-size: 0.85rem;
}

dl {
  display: grid;
  gap: 0.25rem;
  margin: 0 0 0.5rem;
}

dl div {
  display: flex;
  justify-content: space-between;
  gap: 0.7rem;
}

dt {
  color: var(--muted);
  font-size: 0.75rem;
}

dd {
  margin: 0;
  font-size: 0.78rem;
}

pre {
  margin: 0;
  padding: 0.55rem;
  overflow: auto;
  max-height: 9rem;
  border-radius: 0.45rem;
  background: var(--code-bg);
  font-size: 0.78rem;
  white-space: pre-wrap;
  word-break: break-word;
}

.deleted {
  color: #a12a1e;
  font-weight: 600;
  font-size: 0.82rem;
}

.note {
  margin: 0.6rem 0 0;
  font-size: 0.8rem;
  color: #93330a;
}

.actions {
  display: flex;
  flex-wrap: wrap;
  gap: 0.5rem;
  margin-top: 0.8rem;
}

button {
  font: inherit;
  font-size: 0.82rem;
  padding: 0.38rem 0.75rem;
  border-radius: 0.45rem;
  border: 1px solid var(--border);
  background: var(--panel);
  color: var(--text);
  cursor: pointer;
}

button.primary {
  background: #1d4ed8;
  border-color: #1d4ed8;
  color: #fff;
}

button.danger {
  border-color: #f2b8b2;
  color: #a12a1e;
  background: #fdeceb;
}

button:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.merge-editor {
  margin-top: 0.8rem;
  display: grid;
  gap: 0.4rem;
}

.merge-editor label {
  font-size: 0.8rem;
  color: var(--muted);
}

textarea {
  font: 0.8rem/1.45 ui-monospace, SFMono-Regular, Consolas, monospace;
  border: 1px solid var(--border);
  border-radius: 0.5rem;
  padding: 0.55rem;
  background: var(--code-bg);
  color: var(--text);
  resize: vertical;
}

.resolution {
  margin: 0.75rem 0 0;
  font-size: 0.8rem;
  color: var(--muted);
}
</style>
