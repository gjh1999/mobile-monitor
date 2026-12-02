<script setup lang="ts">
import { computed } from 'vue'
import RecoveryPanel from './RecoveryPanel.vue'
import ScheduleSelect from './ScheduleSelect.vue'
import StatusBadge from './StatusBadge.vue'
import {
  DEVICE_ROLE_LABELS,
  WAIT_REASON_LABELS,
  type ProjectSyncView,
  type SyncPolicy,
} from '../sync/types.js'

const props = defineProps<{
  project: ProjectSyncView
}>()

const emit = defineEmits<{
  retry: []
  'update:policy': [policy: SyncPolicy]
}>()

const leaseText = computed(() => {
  const lease = props.project.lease
  if (!lease) return '无活动租约'
  return `${lease.leaseId} · ${lease.deviceId} · fencing ${lease.fencingToken}${lease.valid ? '' : '（已失效）'}`
})

const openConflicts = computed(
  () => props.project.conflicts.filter((conflict) => conflict.status === 'open').length,
)

function fmtTime(value: number | null | undefined): string {
  if (value === null || value === undefined) return '—'
  return new Date(value * 1000).toLocaleString('zh-CN', { hour12: false })
}

function short(hash: string | null | undefined): string {
  return hash ? `${hash.slice(0, 16)}…` : '—'
}
</script>

<template>
  <section class="sync-card" :data-phase="project.phase">
    <header class="card-header">
      <div class="title-block">
        <p class="eyebrow">项目</p>
        <h2>{{ project.displayName }}</h2>
        <p class="project-id">{{ project.projectId }} · {{ project.workspaceId }}</p>
      </div>
      <div class="header-actions">
        <StatusBadge :phase="project.phase" />
        <ScheduleSelect
          :model-value="project.policy"
          @update:model-value="emit('update:policy', $event)"
        />
      </div>
    </header>

    <dl class="meta-grid">
      <div>
        <dt>登记分支</dt>
        <dd>
          {{ project.branch }}
          <span v-if="project.branch !== project.registeredBranch" class="warn">与登记不一致</span>
        </dd>
      </div>
      <div>
        <dt>本机角色</dt>
        <dd>{{ DEVICE_ROLE_LABELS[project.role] }}（{{ project.deviceId }}）</dd>
      </div>
      <div>
        <dt>写入租约</dt>
        <dd>{{ leaseText }}</dd>
      </div>
      <div>
        <dt>事件游标</dt>
        <dd class="numeric">
          {{ project.cursor }} / 头部 {{ project.headSeq }}
        </dd>
      </div>
      <div>
        <dt>ACK</dt>
        <dd :class="project.ackAllowed ? 'ok' : 'blocked'">
          {{ project.ackAllowed ? '允许' : '已禁止' }}
        </dd>
      </div>
      <div>
        <dt>更新时间</dt>
        <dd>{{ fmtTime(project.updatedAt) }}</dd>
      </div>
    </dl>

    <section v-if="project.phase === 'waiting'" class="notice waiting">
      <h3>等待同步</h3>
      <p v-if="project.waitReason">
        原因：{{ WAIT_REASON_LABELS[project.waitReason] }}
      </p>
      <p v-if="project.waitDetail" class="muted">{{ project.waitDetail }}</p>
      <p v-if="project.nextRunAt !== undefined && project.nextRunAt !== null" class="muted">
        预计调度：{{ fmtTime(project.nextRunAt) }}
      </p>
    </section>

    <section v-if="project.writeFailure" class="notice failure">
      <h3>写盘失败，游标停在 {{ project.cursor }}</h3>
      <p>
        事件 {{ project.writeFailure.seq }}（{{ project.writeFailure.path }}）目标版本
        {{ project.writeFailure.targetVersion }}，SHA-256
        <code :title="project.writeFailure.targetSha256 ?? ''">
          {{ short(project.writeFailure.targetSha256) }}
        </code>
      </p>
      <p class="muted">
        {{ project.writeFailure.code }}：{{ project.writeFailure.message }}；
        事件 {{ project.writeFailure.ackForbiddenSeq }} 不得 ACK。
      </p>
      <button type="button" class="primary" @click="emit('retry')">重试写入</button>
    </section>

    <section v-if="openConflicts > 0" class="notice conflict">
      <h3>冲突待解决（{{ openConflicts }}）</h3>
      <p>双方内容与冲突副本已保存；解决前不会自动覆盖任何一侧。</p>
    </section>

    <RecoveryPanel v-if="project.recovery" :recovery="project.recovery" />

    <section class="pending">
      <h3>待传队列（{{ project.pending.length }}）</h3>
      <p v-if="project.pending.length === 0" class="muted">没有待传变化</p>
      <ul v-else>
        <li v-for="operation in project.pending" :key="operation.operationId">
          <span class="op-type">{{ operation.type }}</span>
          <code class="path">{{ operation.path }}</code>
          <span class="base">base v{{ operation.baseVersion }}</span>
          <code class="hash" :title="operation.sha256 ?? ''">{{ short(operation.sha256) }}</code>
          <span class="op-id">{{ operation.operationId }}</span>
          <span v-if="operation.note" class="note">{{ operation.note }}</span>
        </li>
      </ul>
    </section>

    <section v-if="project.conflicts.length > 0" class="conflict-summary">
      <h3>冲突记录（{{ project.conflicts.length }}）</h3>
      <ul>
        <li v-for="conflict in project.conflicts" :key="conflict.conflictId">
          <code>{{ conflict.path }}</code>
          <span>{{ conflict.status === 'open' ? '待解决' : '已解决' }}</span>
          <span class="muted">副本 {{ conflict.copyPath }}</span>
        </li>
      </ul>
    </section>
  </section>
</template>

<style scoped>
.sync-card {
  border: 1px solid var(--border);
  border-radius: 0.9rem;
  background: var(--panel);
  padding: 1.1rem 1.2rem;
  display: grid;
  gap: 0.9rem;
}

.card-header {
  display: flex;
  justify-content: space-between;
  gap: 1rem;
  flex-wrap: wrap;
}

.eyebrow {
  margin: 0;
  font-size: 0.72rem;
  letter-spacing: 0.12em;
  text-transform: uppercase;
  color: var(--muted);
}

h2 {
  margin: 0.15rem 0;
  font-size: 1.2rem;
}

.project-id {
  margin: 0;
  font-size: 0.78rem;
  color: var(--muted);
}

.header-actions {
  display: flex;
  align-items: center;
  gap: 0.8rem;
  flex-wrap: wrap;
}

.meta-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
  gap: 0.55rem 1rem;
  margin: 0;
}

.meta-grid div {
  display: grid;
  gap: 0.15rem;
}

dt {
  font-size: 0.72rem;
  color: var(--muted);
}

dd {
  margin: 0;
  font-size: 0.82rem;
  word-break: break-word;
}

.numeric {
  font-variant-numeric: tabular-nums;
}

.ok {
  color: #1c7c4a;
}

.blocked,
.warn {
  color: #a12a1e;
}

.warn {
  margin-left: 0.4rem;
  font-size: 0.75rem;
}

.notice {
  border-radius: 0.7rem;
  padding: 0.75rem 0.9rem;
  border: 1px solid var(--border);
}

.notice h3,
.pending h3,
.conflict-summary h3 {
  margin: 0 0 0.35rem;
  font-size: 0.88rem;
}

.notice p {
  margin: 0.25rem 0;
  font-size: 0.82rem;
}

.notice.waiting {
  background: #fff9ec;
  border-color: #f0d79a;
}

.notice.failure {
  background: #fdeceb;
  border-color: #f2b8b2;
}

.notice.conflict {
  background: #fff3e7;
  border-color: #f4c79e;
}

.muted {
  color: var(--muted);
}

.pending ul,
.conflict-summary ul {
  list-style: none;
  margin: 0;
  padding: 0;
  display: grid;
  gap: 0.35rem;
}

.pending li,
.conflict-summary li {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 0.55rem;
  font-size: 0.8rem;
  padding: 0.35rem 0.45rem;
  border-radius: 0.45rem;
  background: var(--code-bg);
}

.op-type {
  font-weight: 600;
}

.base,
.op-id,
.note {
  color: var(--muted);
  font-size: 0.75rem;
}

.note {
  flex-basis: 100%;
}

button {
  font: inherit;
  font-size: 0.82rem;
  padding: 0.38rem 0.8rem;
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
</style>
