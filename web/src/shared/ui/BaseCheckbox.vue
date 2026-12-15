<script setup lang="ts">
import { useId } from 'vue';

const props = withDefaults(
  defineProps<{
    disabled?: boolean;
  }>(),
  {
    disabled: false,
  },
);

const model = defineModel<boolean>({ required: true });
const inputId = useId();

function onChange(event: Event): void {
  const target = event.target as HTMLInputElement;
  if (props.disabled) {
    target.checked = model.value;
    event.preventDefault();
    return;
  }
  model.value = target.checked;
}
</script>

<template>
  <label :for="inputId" class="base-checkbox" :class="{ 'is-disabled': disabled }">
    <input
      :id="inputId"
      type="checkbox"
      class="visually-hidden base-checkbox__input"
      :checked="model"
      :disabled="disabled"
      @change="onChange"
    />
    <span class="base-checkbox__box" :class="{ 'is-checked': model }" aria-hidden="true">
      <svg v-if="model" viewBox="0 0 16 16" class="base-checkbox__icon" aria-hidden="true">
        <path d="M3.5 8.5 6.5 11.5 12.5 4.5" />
      </svg>
    </span>
    <span class="base-checkbox__label">
      <slot />
    </span>
  </label>
</template>

<style scoped>
.visually-hidden {
  position: absolute;
  width: 1px;
  height: 1px;
  margin: -1px;
  padding: 0;
  overflow: hidden;
  clip-path: inset(50%);
  white-space: nowrap;
  border: 0;
}

.base-checkbox {
  position: relative;
  display: inline-flex;
  align-items: flex-start;
  gap: 0.5rem;
  cursor: pointer;
  user-select: none;
}

.base-checkbox.is-disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.base-checkbox__input {
  top: 0.1875rem;
  left: 0;
  width: 16px;
  height: 16px;
  margin: 0;
  opacity: 0;
  clip-path: none;
  overflow: visible;
  z-index: 1;
  cursor: inherit;
}

.base-checkbox__box {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 16px;
  height: 16px;
  margin-top: 0.1875rem;
  border-radius: var(--radius-sm);
  border: 1px solid var(--color-border-control);
  background-color: var(--color-card);
  color: var(--color-primary-text);
  flex-shrink: 0;
  transition:
    background-color 120ms cubic-bezier(0.2, 0, 0, 1),
    border-color 120ms cubic-bezier(0.2, 0, 0, 1);
}

.base-checkbox:not(.is-disabled):hover .base-checkbox__box {
  border-color: var(--color-primary);
}

.base-checkbox__input:checked + .base-checkbox__box,
.base-checkbox__box.is-checked {
  background-color: var(--color-primary);
  border-color: var(--color-primary);
}

.base-checkbox__input:focus-visible + .base-checkbox__box {
  outline: 2px solid var(--color-focus);
  outline-offset: 2px;
}

.base-checkbox__icon {
  width: 12px;
  height: 12px;
  fill: none;
  stroke: currentcolor;
  stroke-width: 2.25;
  stroke-linecap: round;
  stroke-linejoin: round;
}

.base-checkbox__label {
  font-size: 0.9375rem;
  font-weight: 500;
  line-height: 1.4;
  color: var(--color-text);
}
</style>
