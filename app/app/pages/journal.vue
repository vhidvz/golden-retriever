<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { api, type JournalRow } from "~/lib/api";
import { fill, formatDate, formatNumber, formatTime } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

// The command's own bound is 5,000; the page reads the most recent sixty (design §Journal).
const SHOWN = 60;
// The store keeps the last 5,000 events, pruned when it opens; the page states it, not sets it.
const RETAINED = 5_000;

type Day = { key: string; label: string; rows: JournalRow[] };

const { lang, t } = useI18n();

// `null` while the read is in flight, so an empty list is the empty state and not "loading".
const journal = ref<JournalRow[] | null>(null);
const journalFailed = ref(false);
const exporting = ref(false);
const exportedPath = ref<string | null>(null);
const exportFailed = ref(false);

/**
 * The events grouped by the day they happened in the person's own calendar. The command
 * returns the newest first, so the groups come newest day first too.
 */
const days = computed<Day[]>(() => {
  const groups: Day[] = [];
  const byKey = new Map<string, Day>();
  for (const row of journal.value ?? []) {
    const when = new Date(row.ts * 1000);
    // A local calendar day, used only as a key; the heading is worded by the date formatter.
    const key = `${when.getFullYear()}-${when.getMonth()}-${when.getDate()}`;
    let day = byKey.get(key);
    if (!day) {
      day = { key, label: formatDate(lang.value, row.ts), rows: [] };
      byKey.set(key, day);
      groups.push(day);
    }
    day.rows.push(row);
  }
  return groups;
});

/** The kind in plain words; a kind this version does not know reads as something neutral. */
function kindLabel(kind: string): string {
  const kinds = t.value.journal.kinds;
  // An own-key check, so a future kind named like an object method still reads as neutral.
  if (!Object.hasOwn(kinds, kind)) return t.value.journal.unknownKind;
  return kinds[kind] ?? t.value.journal.unknownKind;
}

onMounted(() => {
  journalFailed.value = false;
  api
    .journalList(SHOWN)
    .then((rows) => {
      journal.value = rows;
    })
    .catch(() => {
      // The section must leave "Loading…" and say the read failed.
      journalFailed.value = true;
    });
});

/** Writes the whole export and shows the full path the shell reports. */
function runExport(): void {
  if (exporting.value) return;
  exporting.value = true;
  exportedPath.value = null;
  exportFailed.value = false;
  api
    .exportData()
    .then((result) => {
      exportedPath.value = result.path;
    })
    .catch(() => {
      exportFailed.value = true;
    })
    .finally(() => {
      exporting.value = false;
    });
}

</script>

<template>
  <header class="page-head">
    <h1>{{ t.journal.title }}</h1>
    <p class="muted">{{ t.journal.intro }}</p>
  </header>

  <section class="card events">
    <h2>{{ t.journal.events }}</h2>
    <p class="muted small retention">{{ fill(t.journal.retention, { count: formatNumber(lang, RETAINED) }) }}</p>
    <p v-if="journalFailed" role="alert" class="warn">{{ t.journal.loadFailed }}</p>
    <p v-else-if="journal === null" class="muted">{{ t.common.loading }}</p>
    <p v-else-if="journal.length === 0" class="muted">{{ t.journal.empty }}</p>
    <div v-else class="days">
      <section v-for="day in days" :key="day.key" class="day">
        <h3>{{ day.label }}</h3>
        <ul>
          <li v-for="row in day.rows" :key="row.id">
            <span class="kind">{{ kindLabel(row.kind) }}</span>
            <time class="time muted small" :datetime="new Date(row.ts * 1000).toISOString()">{{ formatTime(lang, row.ts) }}</time>
          </li>
        </ul>
      </section>
    </div>
  </section>

  <section class="card export">
    <h2>{{ t.journal.exportTitle }}</h2>
    <p class="muted">{{ t.journal.exportIntro }}</p>
    <button type="button" :disabled="exporting" @click="runExport">
      {{ exporting ? t.journal.exporting : t.journal.exportAction }}
    </button>
    <!-- Persistent from mount, so the result (a path or a failure) is announced; a region
         inserted together with its text is not. The path keeps its left-to-right direction in
         the announcement, and the visible copy below is hidden from the accessibility tree so
         the result is read once, not twice. -->
    <p class="sr-only" aria-live="polite" aria-atomic="true">
      <template v-if="exportedPath">{{ t.journal.exported }} <span dir="ltr">{{ exportedPath }}</span></template>
      <template v-else-if="exportFailed">{{ t.journal.exportFailed }}</template>
    </p>
    <p v-if="exportedPath" class="muted small saved" aria-hidden="true">
      {{ t.journal.exported }}
      <span dir="ltr">{{ exportedPath }}</span>
    </p>
    <p v-if="exportFailed" class="warn" aria-hidden="true">{{ t.journal.exportFailed }}</p>
  </section>
</template>
