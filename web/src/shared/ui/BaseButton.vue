<script setup lang="ts">
const props = withDefaults(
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

const emit = defineEmits<{
  click: [event: MouseEvent];
}>();

function onClick(event: MouseEvent): void {
  if (props.disabled) {
    event.preventDefault();
    return;
  }
  emit('click', event);
}
</script>

<template>
  <button
    :type="type"
    :disabled="disabled"
    class="base-button"
    :class="[`is-${variant}`, { 'is-block': block }]"
    @click="onClick"
  >
    <slot />
  </button>
</template>

<style scoped>
.base-button {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 0.375rem;
  font: inherit;
  font-weight: 500;
  border-radius: var(--radius);
  border: 1px solid transparent;
  cursor: pointer;
  user-select: none;
  transition:
    background-color 120ms cubic-bezier(0.2, 0, 0, 1),
    border-color 120ms cubic-bezier(0.2, 0, 0, 1),
    color 120ms cubic-bezier(0.2, 0, 0, 1);
}

.base-button:focus-visible {
  outline: 2px solid var(--color-focus);
  outline-offset: 2px;
}

.base-button:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.is-primary,
.is-ghost {
  height: 2.5rem;
  padding: 0 1.125rem;
  font-size: 0.875rem;
  line-height: 1;
  white-space: nowrap;
}

.is-primary {
  background-color: var(--color-primary);
  border-color: var(--color-primary);
  color: var(--color-primary-text);
}

.is-primary:hover:not(:disabled) {
  background-color: var(--color-primary-hover);
  border-color: var(--color-primary-hover);
}

.is-primary:active:not(:disabled) {
  background-color: var(--color-primary-active);
  border-color: var(--color-primary-active);
}

.is-ghost {
  background-color: var(--color-card);
  border-color: var(--color-border);
  color: var(--color-text);
}

.is-ghost:hover:not(:disabled) {
  background-color: var(--color-surface-hover);
  border-color: var(--color-border-control);
}

.is-link {
  background: none;
  border-color: transparent;
  color: var(--color-link);
  padding: 0;
  min-height: 0;
  text-decoration: underline;
}

.is-link:disabled {
  opacity: 0.45;
}

.is-block {
  display: flex;
  width: 100%;
}

.is-link.is-block {
  display: block;
}
</style>
