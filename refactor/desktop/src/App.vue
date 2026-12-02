<script setup lang="ts">
import { computed, ref } from 'vue'
import ConflictCard from './components/ConflictCard.vue'
import ConversationDemoPanel from './components/ConversationDemoPanel.vue'
import ConversationPilotPanel from './components/ConversationPilotPanel.vue'
import StatusBadge from './components/StatusBadge.vue'
import SyncStatusCard from './components/SyncStatusCard.vue'
import { useDemoStore } from './demoStore.js'
import type { ConflictAction, SyncPolicy } from './sync/types.js'

const store = useDemoStore()
const { state, selected, fixtureId, protocolVersion } = store

const mode = ref<'files' | 'conversations'>('files')
const conversationPilot = import.meta.env.VITE_LANXI_P2_PILOT === true
const project = computed(() => selected.value?.project)

function onResolve(conflictId: string, action: ConflictAction, mergedText?: string): void {
  void store.resolveConflictAction(conflictId, action, mergedText)
}

function onPolicyChange(policy: SyncPolicy): void {
  store.changePolicy(policy)
}
</script>

<template>
  <div class="app-shell">
    <header class="app-header">
      <div>
        <p class="brand">澜汐 LANXI</p>
        <h1>项目同步状态与冲突视图</h1>
        <p v-if="mode === 'files'" class="subtitle">
          P1 固定样例 · 协议 {{ protocolVersion }} · 夹具 {{ fixtureId }}
        </p>
        <p v-else class="subtitle">{{ conversationPilot ? '会话同步 · 本地试点' : '会话同步 · 固定样例' }}</p>
      </div>
      <p class="build-note">Vue 3 + TypeScript / C2 候选</p>
    </header>

    <nav class="mode-tabs" aria-label="桌面端视图">
      <button
        type="button"
        :class="{ active: mode === 'files' }"
        :aria-pressed="mode === 'files'"
        @click="mode = 'files'"
      >
        文件同步
      </button>
      <button
        type="button"
        :class="{ active: mode === 'conversations' }"
        :aria-pressed="mode === 'conversations'"
        @click="mode = 'conversations'"
      >
        会话同步
      </button>
    </nav>

    <div v-if="mode === 'files'" class="layout">
      <nav class="scenario-rail" aria-label="固定样例">
        <h2>样例场景</h2>
        <button
          v-for="scenario in state.scenarios"
          :key="scenario.id"
          type="button"
          class="scenario-button"
          :class="{ active: scenario.id === state.selectedId }"
          :aria-pressed="scenario.id === state.selectedId"
          @click="store.selectScenario(scenario.id)"
        >
          <span class="scenario-title">{{ scenario.title }}</span>
          <StatusBadge :phase="scenario.project.phase" />
        </button>
      </nav>

      <main v-if="selected && project" class="workspace">
        <section class="scenario-intro">
          <h2>{{ selected.title }}</h2>
          <p>{{ selected.summary }}</p>
        </section>

        <SyncStatusCard
          :project="project"
          @retry="store.retryWriteFailure()"
          @update:policy="onPolicyChange"
        />

        <section v-if="project.conflicts.length > 0" class="conflicts">
          <h2>冲突双方</h2>
          <ConflictCard
            v-for="conflict in project.conflicts"
            :key="conflict.conflictId"
            :conflict="conflict"
            @resolve="(action, mergedText) => onResolve(conflict.conflictId, action, mergedText)"
          />
        </section>

        <section class="expectations">
          <h2>固定断言</h2>
          <ul>
            <li v-for="expectation in selected.expectations" :key="expectation">
              {{ expectation }}
            </li>
          </ul>
        </section>

        <p v-if="state.message" class="toast" role="status">{{ state.message }}</p>
      </main>
    </div>

    <ConversationPilotPanel v-else-if="conversationPilot" />
    <ConversationDemoPanel v-else />

    <footer class="app-footer">
      <p v-if="mode === 'files'">
        固定样例只使用 B0 夹具字节与回环测试数据。真实 A/B 双客户端联调入口见
        <code>refactor/tests/desktop/README.md</code>；A1、B1 未交付前单列待验。
      </p>
      <p v-else-if="!conversationPilot">
        会话样例只使用 P2 协议固定数据与内存替身。真实 A2 Rust outbox 与 B2 Go
        服务未交付到本副本前，真实双端联调单列待验。
      </p>
    </footer>
  </div>
</template>

<style scoped>
.app-shell {
  max-width: 1200px;
  margin: 0 auto;
  padding: 1.4rem 1.3rem 2rem;
  display: grid;
  gap: 1.1rem;
}

.app-header {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: 1rem;
  flex-wrap: wrap;
}

.brand {
  margin: 0;
  font-size: 0.78rem;
  letter-spacing: 0.18em;
  color: #1d4ed8;
  font-weight: 700;
}

h1 {
  margin: 0.2rem 0 0.25rem;
  font-size: 1.5rem;
}

.subtitle,
.build-note {
  margin: 0;
  font-size: 0.8rem;
  color: var(--muted);
}

.mode-tabs {
  display: inline-flex;
  gap: 0.3rem;
  padding: 0.25rem;
  border: 1px solid var(--border);
  border-radius: 0.7rem;
  background: var(--panel);
  justify-self: start;
}

.mode-tabs button {
  font: inherit;
  padding: 0.4rem 0.9rem;
  border: 1px solid transparent;
  border-radius: 0.55rem;
  background: transparent;
  color: var(--text);
  cursor: pointer;
  font-size: 0.82rem;
}

.mode-tabs button.active {
  border-color: #1d4ed8;
  background: #eef4ff;
  color: #1d4ed8;
  font-weight: 600;
}

.layout {
  display: grid;
  grid-template-columns: minmax(230px, 290px) minmax(0, 1fr);
  gap: 1.1rem;
  align-items: start;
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
  gap: 0.35rem;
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

.workspace {
  display: grid;
  gap: 1rem;
  min-width: 0;
}

.scenario-intro h2,
.conflicts h2,
.expectations h2 {
  margin: 0 0 0.35rem;
  font-size: 1rem;
}

.scenario-intro p {
  margin: 0;
  color: var(--muted);
  font-size: 0.85rem;
  line-height: 1.55;
}

.conflicts {
  display: grid;
  gap: 0.7rem;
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
  font-size: 0.82rem;
  color: var(--muted);
}

.toast {
  margin: 0;
  padding: 0.65rem 0.85rem;
  border-radius: 0.6rem;
  background: #eef4ff;
  border: 1px solid #c7d9ff;
  font-size: 0.82rem;
}

.app-footer {
  border-top: 1px solid var(--border);
  padding-top: 0.8rem;
  font-size: 0.78rem;
  color: var(--muted);
}

@media (max-width: 820px) {
  .layout {
    grid-template-columns: 1fr;
  }

  .scenario-rail {
    position: static;
  }
}
</style>
