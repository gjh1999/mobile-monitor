<script setup lang="ts">
import { computed } from 'vue'
import ConversationBubble from './ConversationBubble.vue'
import DeletionProgressCard from './DeletionProgressCard.vue'
import { useConversationDemo } from '../conversationDemo.js'

const store = useConversationDemo()
const { state, selected, snapshot, selectedThread, selectScenario, selectThread, setDraft, runAction } =
  store

const activeDeletion = computed(() => snapshot.value?.deletions.at(-1))

function onDraftInput(event: Event): void {
  setDraft((event.target as HTMLInputElement).value)
}

function onSubmit(): void {
  void runAction('send')
}
</script>

<template>
  <div v-if="!snapshot" class="conversation-loading">
    <p v-if="state.error" class="error">{{ state.error }}</p>
    <p v-else>正在准备会话固定样例…</p>
  </div>

  <div v-else class="conversation-demo">
    <nav class="scenario-rail" aria-label="会话固定样例">
      <h2>会话样例</h2>
      <button
        v-for="scenario in state.scenarios"
        :key="scenario.id"
        type="button"
        class="scenario-button"
        :class="{ active: scenario.id === state.selectedId }"
        :aria-pressed="scenario.id === state.selectedId"
        @click="selectScenario(scenario.id)"
      >
        <span class="scenario-title">{{ scenario.title }}</span>
        <span class="scenario-hint">{{ scenario.expectations[0] }}</span>
      </button>
    </nav>

    <main v-if="selected" class="conversation-main">
      <section class="scenario-intro">
        <div class="intro-head">
          <h2>{{ selected.title }}</h2>
          <span class="mode-chip">会话镜像 · {{ snapshot.deviceId }}</span>
        </div>
        <p>{{ selected.summary }}</p>
      </section>

      <section class="thread-panel">
        <header class="thread-header">
          <div class="thread-tabs" role="tablist" aria-label="线程">
            <button
              v-for="thread in snapshot.threads"
              :key="thread.threadId"
              type="button"
              role="tab"
              class="thread-tab"
              :class="{ active: thread.threadId === selectedThread?.threadId, deleted: thread.deleted }"
              :aria-selected="thread.threadId === selectedThread?.threadId"
              @click="selectThread(thread.threadId)"
            >
              {{ thread.title }}
              <small>{{ thread.threadId }}</small>
              <span v-if="thread.deleted" class="deleted-chip">已删除</span>
            </button>
          </div>
          <span v-if="snapshot.offline" class="offline-chip">离线</span>
          <span v-else class="online-chip">在线</span>
        </header>

        <section v-if="selectedThread" class="thread-body">
          <div class="thread-meta">
            <span v-if="selectedThread.deleted" class="notice deleted">
              删除标记已生效：投影与待传项已清理，迟到事件不会重建该线程。
            </span>
            <span v-else>
              事件游标 {{ selectedThread.cursor }} / 头部 {{ selectedThread.headSeq }} ·
              {{ selectedThread.items.length }} 条记录，均只读展示
            </span>
          </div>

          <ol v-if="selectedThread.items.length > 0" class="bubbles">
            <ConversationBubble
              v-for="item in selectedThread.items"
              :key="`${selectedThread.threadId}:${item.itemId}:${item.seq ?? 'local'}`"
              :item="item"
            />
          </ol>
          <p v-else class="empty">该线程当前没有可展示的记录。</p>
        </section>

        <form v-if="snapshot.canCompose" class="composer" @submit.prevent="onSubmit">
          <label for="conversation-draft">本机消息</label>
          <div class="composer-row">
            <input
              id="conversation-draft"
              :value="state.draft"
              type="text"
              autocomplete="off"
              placeholder="发送后气泡立即显示；离线时保持待发"
              @input="onDraftInput"
            />
            <button type="submit" class="primary" :disabled="state.busy">
              {{ state.busy ? '处理中…' : '发送' }}
            </button>
          </div>
          <p class="composer-hint">
            固定样例：气泡先出现，持久化成功后才调用来源适配器；持久化失败时输入保留。
          </p>
        </form>
      </section>

      <section class="actions">
        <button
          v-for="action in selected.actions"
          :key="action.id"
          type="button"
          :disabled="state.busy"
          :title="action.hint"
          @click="runAction(action.id)"
        >
          {{ action.label }}
        </button>
      </section>

      <section v-if="activeDeletion" class="deletion-section">
        <DeletionProgressCard
          :deletion="activeDeletion"
          :progress="snapshot.progress"
        />
      </section>

      <section class="counters">
        <h3>固定样例观察值</h3>
        <dl>
          <div>
            <dt>来源适配器调用</dt>
            <dd>{{ snapshot.counters.adapterSends }} 次</dd>
          </div>
          <div>
            <dt>适配器回执查询</dt>
            <dd>{{ snapshot.counters.adapterLookups }} 次</dd>
          </div>
          <div>
            <dt>服务端事件</dt>
            <dd>{{ snapshot.counters.eventsPosted }} 条</dd>
          </div>
          <div>
            <dt>服务端去重</dt>
            <dd>{{ snapshot.counters.eventsDeduped }} 次</dd>
          </div>
          <div>
            <dt>删除标记</dt>
            <dd>{{ snapshot.counters.tombstones }} 条</dd>
          </div>
          <div>
            <dt>迟到事件拒绝（410）</dt>
            <dd>{{ snapshot.counters.lateRejected }} 次</dd>
          </div>
          <div>
            <dt>历史回放</dt>
            <dd>{{ snapshot.counters.replays }} 次</dd>
          </div>
          <div>
            <dt>工具重新执行</dt>
            <dd class="ok">{{ snapshot.counters.toolExecutions }} 次</dd>
          </div>
        </dl>
      </section>

      <p v-if="state.message || snapshot.banner" class="banner" role="status">
        {{ state.message || snapshot.banner }}
      </p>

      <section class="expectations">
        <h3>本样例断言</h3>
        <ul>
          <li v-for="expectation in selected.expectations" :key="expectation">
            {{ expectation }}
          </li>
        </ul>
      </section>
    </main>
  </div>
</template>

<style scoped>
.conversation-demo {
  display: grid;
  grid-template-columns: minmax(230px, 290px) minmax(0, 1fr);
  gap: 1.1rem;
  align-items: start;
}

.conversation-loading {
  padding: 1rem;
  border: 1px dashed var(--border);
  border-radius: 0.8rem;
  color: var(--muted);
}

.scenario-rail {
  display: grid;
  gap: 0.5rem;
  padding: 0.9rem;
  border: 1px solid var(--border);
  border-radius: 0.9rem;
  background: var(--panel);
  position: sticky;
  top: 1rem;
}

.scenario-rail h2 {
  margin: 0 0 0.2rem;
  font-size: 0.85rem;
  color: var(--muted);
}

.scenario-button {
  font: inherit;
  text-align: left;
  display: grid;
  gap: 0.25rem;
  padding: 0.55rem 0.65rem;
  border-radius: 0.6rem;
  border: 1px solid transparent;
  background: transparent;
  color: var(--text);
  cursor: pointer;
}

.scenario-button:hover {
  background: var(--code-bg);
}

.scenario-button.active {
  border-color: #1d4ed8;
  background: #eef4ff;
}

.scenario-title {
  font-size: 0.82rem;
  font-weight: 600;
}

.scenario-hint {
  font-size: 0.7rem;
  color: var(--muted);
}

.conversation-main {
  display: grid;
  gap: 1rem;
  min-width: 0;
}

.intro-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 0.8rem;
  flex-wrap: wrap;
}

.scenario-intro h2 {
  margin: 0;
  font-size: 1.05rem;
}

.scenario-intro p {
  margin: 0.35rem 0 0;
  color: var(--muted);
  font-size: 0.84rem;
  line-height: 1.55;
}

.mode-chip,
.offline-chip,
.online-chip,
.deleted-chip {
  border-radius: 999px;
  padding: 0.2rem 0.6rem;
  font-size: 0.72rem;
  border: 1px solid var(--border);
}

.mode-chip {
  color: #5b3a9e;
  background: #f0ebfc;
  border-color: #cfc0f0;
}

.offline-chip {
  color: #8a5a00;
  background: #fff6df;
  border-color: #f0d79a;
}

.online-chip {
  color: #1c7c4a;
  background: #e5f6ec;
  border-color: #b9e5cb;
}

.thread-panel {
  border: 1px solid var(--border);
  border-radius: 0.9rem;
  background: var(--panel);
  padding: 0.8rem;
  display: grid;
  gap: 0.7rem;
}

.thread-header {
  display: flex;
  justify-content: space-between;
  gap: 0.6rem;
  align-items: flex-start;
  flex-wrap: wrap;
}

.thread-tabs {
  display: flex;
  flex-wrap: wrap;
  gap: 0.4rem;
}

.thread-tab {
  font: inherit;
  display: inline-flex;
  align-items: center;
  gap: 0.4rem;
  padding: 0.35rem 0.65rem;
  border-radius: 0.55rem;
  border: 1px solid var(--border);
  background: transparent;
  color: var(--text);
  cursor: pointer;
  font-size: 0.8rem;
}

.thread-tab small {
  color: var(--muted);
  font-size: 0.68rem;
}

.thread-tab.active {
  border-color: #1d4ed8;
  background: #eef4ff;
}

.thread-tab.deleted {
  text-decoration: line-through;
  color: var(--muted);
}

.deleted-chip {
  color: #a12a1e;
  background: #fdeceb;
  border-color: #f2b8b2;
  font-size: 0.66rem;
}

.thread-body {
  display: grid;
  gap: 0.5rem;
}

.thread-meta {
  font-size: 0.74rem;
  color: var(--muted);
}

.notice.deleted {
  display: block;
  border: 1px solid #f2b8b2;
  background: #fdf0ef;
  color: #a12a1e;
  border-radius: 0.55rem;
  padding: 0.5rem 0.65rem;
}

.bubbles {
  list-style: none;
  margin: 0;
  padding: 0;
  display: grid;
  gap: 0.5rem;
  max-height: 430px;
  overflow: auto;
}

.empty {
  margin: 0;
  padding: 0.8rem;
  border: 1px dashed var(--border);
  border-radius: 0.6rem;
  color: var(--muted);
  font-size: 0.8rem;
}

.composer {
  display: grid;
  gap: 0.35rem;
  border-top: 1px solid var(--border);
  padding-top: 0.7rem;
}

.composer label {
  font-size: 0.78rem;
  font-weight: 600;
}

.composer-row {
  display: flex;
  gap: 0.5rem;
}

.composer-row input {
  flex: 1;
  font: inherit;
  padding: 0.5rem 0.65rem;
  border-radius: 0.55rem;
  border: 1px solid var(--border);
  background: var(--bg);
  color: var(--text);
}

.primary {
  font: inherit;
  padding: 0.5rem 0.9rem;
  border-radius: 0.55rem;
  border: 1px solid #1d4ed8;
  background: #1d4ed8;
  color: #fff;
  font-weight: 600;
  cursor: pointer;
}

.composer-hint {
  margin: 0;
  font-size: 0.7rem;
  color: var(--muted);
}

.actions {
  display: flex;
  flex-wrap: wrap;
  gap: 0.5rem;
}

.actions button {
  font: inherit;
  padding: 0.45rem 0.8rem;
  border-radius: 0.55rem;
  border: 1px solid var(--border);
  background: var(--panel);
  color: var(--text);
  cursor: pointer;
}

.actions button:disabled,
.primary:disabled {
  opacity: 0.55;
  cursor: progress;
}

.counters {
  border: 1px solid var(--border);
  border-radius: 0.8rem;
  padding: 0.8rem 1rem;
  background: var(--panel);
}

.counters h3,
.expectations h3 {
  margin: 0 0 0.45rem;
  font-size: 0.9rem;
}

.counters dl {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
  gap: 0.5rem;
  margin: 0;
}

.counters dt {
  font-size: 0.7rem;
  color: var(--muted);
}

.counters dd {
  margin: 0.1rem 0 0;
  font-size: 0.86rem;
  font-weight: 600;
}

.ok {
  color: #1c7c4a;
}

.banner {
  margin: 0;
  padding: 0.65rem 0.85rem;
  border-radius: 0.6rem;
  background: #eef4ff;
  border: 1px solid #c7d9ff;
  font-size: 0.82rem;
}

.expectations {
  border: 1px dashed var(--border);
  border-radius: 0.75rem;
  padding: 0.8rem 1rem;
}

.expectations ul {
  margin: 0;
  padding-left: 1.2rem;
  display: grid;
  gap: 0.3rem;
  font-size: 0.8rem;
  color: var(--muted);
}

.error {
  color: #a12a1e;
}

@media (max-width: 820px) {
  .conversation-demo {
    grid-template-columns: 1fr;
  }

  .scenario-rail {
    position: static;
  }
}
</style>
