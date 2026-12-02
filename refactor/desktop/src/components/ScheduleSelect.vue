<script setup lang="ts">
import { SYNC_POLICY_LABELS, SYNC_POLICY_ORDER, type SyncPolicy } from '../sync/types.js'

defineProps<{
  modelValue: SyncPolicy
  disabled?: boolean
}>()

const emit = defineEmits<{
  'update:modelValue': [policy: SyncPolicy]
}>()

function onChange(event: Event): void {
  const value = (event.target as HTMLSelectElement).value as SyncPolicy
  emit('update:modelValue', value)
}
</script>

<template>
  <label class="schedule-select">
    <span>同步策略</span>
    <select :value="modelValue" :disabled="disabled" @change="onChange">
      <option v-for="policy in SYNC_POLICY_ORDER" :key="policy" :value="policy">
        {{ SYNC_POLICY_LABELS[policy] }}
      </option>
    </select>
  </label>
</template>

<style scoped>
.schedule-select {
  display: inline-flex;
  align-items: center;
  gap: 0.5rem;
  font-size: 0.85rem;
  color: var(--muted);
}

select {
  font: inherit;
  color: var(--text);
  background: var(--panel);
  border: 1px solid var(--border);
  border-radius: 0.45rem;
  padding: 0.32rem 0.55rem;
}
</style>
