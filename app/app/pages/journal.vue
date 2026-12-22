<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { api, type DailyNote, type JournalRow } from "~/lib/api";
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
const dailyNotes = ref<DailyNote[] | null>(null);
const dailyFailed = ref(false);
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

/** The friendly name of a trick for the daily line; the internal id never reaches the page. */
function trickName(id: string): string {
  return t.value.train.tricks[id] ?? t.value.common.unknown;
}

/** A list in the reader's language: commas and "and", or the Persian separator and «و». */
function joinParts(parts: string[]): string {
  if (parts.length <= 1) return parts[0] ?? "";
  if (lang.value === "fa") return `${parts.slice(0, -1).join("، ")} و ${parts[parts.length - 1]}`;
  return `${parts.slice(0, -1).join(", ")}, and ${parts[parts.length - 1]}`;
}

/** Whether a local-midnight day timestamp is today, in the reader's calendar. */
function isToday(day: number): boolean {
  const now = new Date();
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime() / 1000;
  return Math.abs(day - today) < 1;
}

/** One plain line in his own voice, from the day's counts and the words he was taught. */
function dailyLine(note: DailyNote, today: boolean): string {
  const d = t.value.journal.daily;
  const count = (value: number) => formatNumber(lang.value, value);
  const parts: string[] = [];
  if (note.watched) parts.push(d.watched);
  if (note.park > 0) parts.push(d.park);
  if (note.napped > 0) parts.push(fill(note.napped === 1 ? d.napOne : d.napMany, { count: count(note.napped) }));
  if (note.fed > 0) parts.push(fill(note.fed === 1 ? d.fedOne : d.fedMany, { count: count(note.fed) }));
  if (note.self_fed > 0) parts.push(d.selfFed);
  if (note.watered > 0) parts.push(fill(note.watered === 1 ? d.wateredOne : d.wateredMany, { count: count(note.watered) }));
  if (note.self_drank > 0) parts.push(d.selfDrank);
  if (note.played > 0) parts.push(d.played);
  if (note.petted > 0) parts.push(fill(note.petted === 1 ? d.pettedOne : d.pettedMany, { count: count(note.petted) }));
  if (note.praised > 0) parts.push(d.praised);
  if (note.treated > 0) parts.push(fill(note.treated === 1 ? d.treatOne : d.treatMany, { count: count(note.treated) }));
  for (const word of note.taught) {
    parts.push(fill(d.learned, { cue: word.cue, trick: trickName(word.trick) }));
  }
  const line = parts.length > 0 ? joinParts(parts) : d.quiet;
  return fill(today ? d.today : d.thatDay, { line });
}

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
  dailyFailed.value = false;
  api
    .journalDaily(7)
    .then((notes) => {
      dailyNotes.value = notes;
    })
    .catch(() => {
      dailyFailed.value = true;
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

  <section class="card daily">
    <h2>{{ t.journal.daily.title }}</h2>
    <p class="muted small">{{ t.journal.daily.intro }}</p>
    <p v-if="dailyFailed && dailyNotes === null" role="alert" class="warn">{{ t.journal.daily.loadFailed }}</p>
    <p v-else-if="dailyNotes === null" class="muted">{{ t.common.loading }}</p>
    <div v-else class="days daily-lines">
      <section v-for="note in dailyNotes" :key="note.day" class="day">
        <h3>{{ formatDate(lang, note.day) }}</h3>
        <p class="daily-line" dir="auto">{{ dailyLine(note, isToday(note.day)) }}</p>
      </section>
    </div>
  </section>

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
