<script setup lang="ts">
import { computed } from 'vue'
import { SYNC_PHASE_LABELS, type SyncPhase } from '../sync/types.js'

const props = defineProps<{
  phase: SyncPhase
}>()

const label = computed(() => SYNC_PHASE_LABELS[props.phase])
</script>

<template>
  <span class="status-badge" :class="`phase-${phase}`" :data-phase="phase">
    <span class="status-dot" aria-hidden="true" />
    {{ label }}
  </span>
</template>

<style scoped>
.status-badge {
  display: inline-flex;
  align-items: center;
  gap: 0.45rem;
  padding: 0.28rem 0.7rem;
  border-radius: 999px;
  font-size: 0.82rem;
  font-weight: 600;
  border: 1px solid transparent;
}

.status-dot {
  width: 0.55rem;
  height: 0.55rem;
  border-radius: 50%;
  background: currentColor;
}

.phase-synced {
  color: #1c7c4a;
  background: #e5f6ec;
  border-color: #b9e5cb;
}

.phase-waiting {
  color: #8a5a00;
  background: #fff6df;
  border-color: #f0d79a;
}

.phase-syncing {
  color: #155e9c;
  background: #e4f1fd;
  border-color: #b6d8f5;
}

.phase-offline {
  color: #5a5f6b;
  background: #eef0f3;
  border-color: #cfd4dc;
}

.phase-write-failed,
.phase-storage-exhausted {
  color: #a12a1e;
  background: #fdeceb;
  border-color: #f2b8b2;
}

.phase-conflict {
  color: #93330a;
  background: #fff0e2;
  border-color: #f4c79e;
}

.phase-recovering {
  color: #5b3a9e;
  background: #f0ebfc;
  border-color: #cfc0f0;
}

.phase-paused {
  color: #5a5f6b;
  background: #eef0f3;
  border-color: #cfd4dc;
}
</style>
