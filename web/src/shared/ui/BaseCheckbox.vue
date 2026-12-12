<script setup lang="ts">
import { SnCheckbox } from '@sonny/ui';

const model = defineModel<boolean>({ required: true });
</script>

<template>
  <SnCheckbox v-model="model">
    <slot />
  </SnCheckbox>
</template>
