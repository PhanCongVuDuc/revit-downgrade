<script setup lang="ts">
import { SnButton } from '@sonny/ui';

withDefaults(
  defineProps<{
    variant?: 'primary' | 'ghost' | 'link';
    block?: boolean;
    disabled?: boolean;
    type?: 'button' | 'submit' | 'reset';
  }>(),
  {
    variant: 'primary',
    block: false,
    disabled: false,
    type: 'button',
  },
);
</script>

<template>
  <button
    v-if="variant === 'link'"
    :type="type"
    :disabled="disabled"
    class="base-button is-link"
    :class="{ 'is-block': block }"
  >
    <slot />
  </button>
  <SnButton
    v-else
    :variant="variant === 'primary' ? 'primary' : 'secondary'"
    size="lg"
    :type="type"
    :disabled="disabled"
    :class="['base-button', { 'is-block': block }]"
  >
    <slot />
  </SnButton>
</template>

<style scoped>
.is-link {
  font: inherit;
  font-weight: 500;
  cursor: pointer;
  background: none;
  border: 1px solid transparent;
  border-radius: var(--radius);
  color: var(--color-link);
  padding: 0;
  min-height: 0;
  text-decoration: underline;
}

.is-link:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.is-block {
  display: flex;
  width: 100%;
}

.is-link.is-block {
  display: block;
}
</style>
