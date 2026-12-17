<script setup lang="ts">
import { useI18n } from 'vue-i18n';
import { RouterLink } from 'vue-router';

import { useLocalePath } from '@/shared/locale/localePath';
import BaseButton from '@/shared/ui/BaseButton.vue';

import { type CheckedFile, csvOf } from '../checkFiles';

const props = defineProps<{
  rows: CheckedFile[];
  checking: boolean;
}>();

const { t, locale } = useI18n();
const lp = useLocalePath();

function kindText(row: CheckedFile): string {
  return row.kind ? t(`convert.kind.${row.kind}`) : '';
}

function savedIn(row: CheckedFile): string {
  return row.year === null ? '' : `Revit ${String(row.year)}`;
}

function opensIn(row: CheckedFile): string {
  return row.year === null ? '' : t('checker.opensIn', { year: row.year });
}

function workshared(row: CheckedFile): string {
  if (row.workshared === null) {
    return '';
  }
  return row.workshared ? t('checker.yes') : t('checker.no');
}

function problem(row: CheckedFile): string {
  return row.problem ? t(`checker.problem.${row.problem}`) : '';
}

function sizeText(size: number): string {
  return `${new Intl.NumberFormat(locale.value, { maximumFractionDigits: 1 }).format(size / 1_048_576)} MB`;
}

function downloadCsv(): void {
  const head = ['file', 'savedIn', 'opensIn', 'type', 'build', 'workshared', 'size', 'status'].map((key) =>
    t(`checker.column.${key}`),
  );
  const body = props.rows.map((row) => [
    row.name,
    savedIn(row),
    opensIn(row),
    kindText(row),
    row.build ?? '',
    workshared(row),
    String(row.size),
    problem(row),
  ]);
  const url = URL.createObjectURL(new Blob([csvOf([head, ...body])], { type: 'text/csv;charset=utf-8' }));
  const link = document.createElement('a');
  link.href = url;
  link.download = 'revit-versions.csv';
  link.click();
  URL.revokeObjectURL(url);
}
</script>

<template>
  <div class="table-wrap">
    <table>
      <thead>
        <tr>
          <th scope="col">{{ t('checker.column.file') }}</th>
          <th scope="col">{{ t('checker.column.savedIn') }}</th>
          <th scope="col">{{ t('checker.column.opensIn') }}</th>
          <th scope="col">{{ t('checker.column.type') }}</th>
          <th scope="col">{{ t('checker.column.build') }}</th>
          <th scope="col">{{ t('checker.column.workshared') }}</th>
          <th scope="col">{{ t('checker.column.size') }}</th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="(row, index) in rows" :key="index">
          <td class="name">{{ row.name }}</td>
          <template v-if="row.problem">
            <td colspan="5" class="problem">{{ problem(row) }}</td>
          </template>
          <template v-else>
            <td class="nowrap">{{ savedIn(row) }}</td>
            <td class="nowrap">{{ opensIn(row) }}</td>
            <td>{{ kindText(row) }}</td>
            <td class="nowrap">{{ row.build }}</td>
            <td>{{ workshared(row) }}</td>
          </template>
          <td class="nowrap">{{ sizeText(row.size) }}</td>
        </tr>
      </tbody>
    </table>
  </div>
  <div class="after">
    <BaseButton variant="ghost" :disabled="checking" @click="downloadCsv">{{ t('checker.csv') }}</BaseButton>
    <p>
      {{ t('checker.next') }}
      <RouterLink :to="lp('/')">{{ t('checker.nextLink') }}</RouterLink>
    </p>
  </div>
</template>

<style scoped>
/* Wider than the text column, so all the columns fit on a desktop screen. */
.table-wrap {
  position: relative;
  left: 50%;
  width: min(64rem, 100vw - 2rem);
  overflow-x: auto;
  margin-top: var(--space-4);
  transform: translateX(-50%);
}

table {
  width: 100%;
  border-collapse: collapse;
  font-size: 0.875rem;
}

th,
td {
  padding: var(--space-2);
  border-bottom: 1px solid var(--color-border);
  text-align: left;
  vertical-align: top;
}

.name {
  min-width: 12rem;
  overflow-wrap: anywhere;
}

.nowrap {
  white-space: nowrap;
}

.problem {
  color: var(--color-danger);
}

.after {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
  margin-top: var(--space-3);
}

.after p {
  margin: 0;
}
</style>
