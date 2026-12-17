<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, shallowRef, useTemplateRef } from 'vue';
import { useI18n } from 'vue-i18n';
import { RouterLink } from 'vue-router';

import { guidePath, GUIDES } from '@/shared/catalog/guides';
import { useLocalePath } from '@/shared/locale/localePath';
import { SITE_NAME, usePageMeta } from '@/shared/seo/pageMeta';
import { authorNode, breadcrumbNode, graph, webApplicationNode, websiteNode } from '@/shared/seo/structuredData';
import BaseButton from '@/shared/ui/BaseButton.vue';

import {
  checkFiles,
  type CheckedFile,
  filesFromDrop,
  isRevitName,
  MAX_FILES,
  picked,
  type PickedFile,
} from './checkFiles';
import CheckerResultList from './components/CheckerResultList.vue';

const i18n = useI18n();
const { t, locale } = i18n;
const lp = useLocalePath();
const filesInput = useTemplateRef<HTMLInputElement>('files');
const folderInput = useTemplateRef<HTMLInputElement>('folder');

const rows = shallowRef<(CheckedFile | undefined)[]>([]);
const checking = ref(false);
/** How many Revit files were left out because the list was full. */
const leftOut = ref(0);
/** Nothing that was added was a Revit file. */
const nothingFound = ref(false);
const over = ref(false);
let depth = 0;
// A newer choice replaces a check still running.
let run = 0;

const path = computed(() => lp('/revit-version-checker'));

usePageMeta(() => ({
  title: t('checker.pageTitle'),
  description: t('checker.description'),
  path: path.value,
  jsonLd: [
    graph(
      authorNode(),
      websiteNode(t('convert.description'), locale.value),
      webApplicationNode({
        name: t('checker.title'),
        description: t('checker.description'),
        path: path.value,
        inLanguage: locale.value,
        operatingSystem: t('convert.schema.operatingSystem'),
        browserRequirements: t('convert.schema.browserRequirements'),
      }),
      breadcrumbNode([
        { name: SITE_NAME, path: lp('/') },
        { name: t('checker.title'), path: path.value },
      ]),
    ),
  ],
}));

interface RawSection {
  heading: string;
  body: string;
}

const sections = computed(() => {
  const messages: unknown = i18n.tm('checker.sections');
  return (messages as RawSection[]).map((s) => ({ heading: i18n.rt(s.heading), body: i18n.rt(s.body) }));
});

const shown = computed(() => rows.value.filter((row) => row !== undefined));
const compatibility = GUIDES.find((guide) => guide.key === 'compatibility');

async function add(chosen: PickedFile[], mine: number) {
  const revit = chosen.filter(({ name }) => isRevitName(name));
  const files = revit.slice(0, MAX_FILES);
  leftOut.value = revit.length - files.length;
  nothingFound.value = chosen.length > 0 && revit.length === 0;
  const results = Array.from<CheckedFile | undefined>({ length: files.length });
  rows.value = [];
  checking.value = files.length > 0;
  await checkFiles(files, (index, row) => {
    if (mine === run) {
      results[index] = row;
      rows.value = [...results];
    }
  });
  if (mine === run) {
    checking.value = false;
  }
}

function onPicked(event: Event) {
  const element = event.target as HTMLInputElement;
  run += 1;
  void add([...(element.files ?? [])].map(picked), run);
  // The same folder can then be chosen again.
  element.value = '';
}

function enter() {
  depth += 1;
  over.value = true;
}

function leave() {
  depth = Math.max(0, depth - 1);
  over.value = depth > 0;
}

function onDrop(event: DragEvent) {
  depth = 0;
  over.value = false;
  if (event.dataTransfer) {
    // The drop's contents are only readable during this event, so its folders are opened right away.
    run += 1;
    const mine = run;
    rows.value = [];
    checking.value = true;
    void filesFromDrop(event.dataTransfer).then((files) => {
      if (mine === run) {
        void add(files, mine);
      }
    });
  }
}

// A file dropped just outside the zone would make the browser open it; only the zone takes drops.
function ignoreStray(event: DragEvent) {
  event.preventDefault();
}

onMounted(() => {
  if (folderInput.value) {
    folderInput.value.webkitdirectory = true;
  }
  window.addEventListener('dragover', ignoreStray);
  window.addEventListener('drop', ignoreStray);
});
onBeforeUnmount(() => {
  run += 1;
  window.removeEventListener('dragover', ignoreStray);
  window.removeEventListener('drop', ignoreStray);
});
</script>

<template>
  <article class="checker">
    <h1>{{ t('checker.title') }}</h1>
    <p class="intro">{{ t('checker.intro') }}</p>

    <div
      class="zone"
      :class="{ 'is-over': over }"
      data-testid="checker-zone"
      @dragenter.prevent="enter"
      @dragover.prevent
      @dragleave="leave"
      @drop.prevent="onDrop"
    >
      <div class="actions">
        <BaseButton @click="filesInput?.click()">{{ t('checker.chooseFiles') }}</BaseButton>
        <BaseButton variant="ghost" @click="folderInput?.click()">{{ t('checker.chooseFolder') }}</BaseButton>
      </div>
      <p class="hint">{{ t('checker.drop', { max: MAX_FILES }) }}</p>
      <p class="hint">{{ t('checker.privacy') }}</p>
      <input
        ref="files"
        type="file"
        hidden
        multiple
        accept=".rvt,.rte,.rfa,.rft"
        :aria-label="t('checker.chooseFiles')"
        @change="onPicked"
      />
      <input ref="folder" type="file" hidden :aria-label="t('checker.chooseFolder')" @change="onPicked" />
    </div>

    <p v-if="nothingFound" class="note" role="status">{{ t('checker.nothingFound') }}</p>
    <p v-if="leftOut > 0" class="note" role="status">{{ t('checker.leftOut', { count: leftOut, max: MAX_FILES }) }}</p>
    <p v-if="checking" class="note" role="status">{{ t('checker.checking') }}</p>

    <CheckerResultList v-if="shown.length > 0" :rows="shown" :checking="checking" />

    <section v-for="section in sections" :key="section.heading">
      <h2>{{ section.heading }}</h2>
      <p>{{ section.body }}</p>
    </section>
    <p v-if="compatibility">
      <RouterLink :to="lp(guidePath(compatibility))">{{ t('guides.articles.compatibility.title') }}</RouterLink>
    </p>
  </article>
</template>

<style scoped>
.intro {
  color: var(--color-text-muted);
}

.zone {
  border: 2px dashed var(--color-border);
  border-radius: 0.75rem;
  padding: var(--space-6) var(--space-3);
  text-align: center;
  transition:
    background 0.15s,
    border-color 0.15s;
}

.zone.is-over {
  background: var(--color-primary-soft);
  border-color: var(--color-primary);
}

.actions {
  display: flex;
  flex-wrap: wrap;
  justify-content: center;
  gap: var(--space-2);
}

.hint {
  margin: var(--space-2) 0 0;
  color: var(--color-text-muted);
  font-size: 0.875rem;
}

.note {
  margin: var(--space-3) 0 0;
  color: var(--color-text-muted);
}

section {
  margin-top: var(--space-6);
}
</style>
