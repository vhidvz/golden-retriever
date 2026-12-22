<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import {
  api,
  errorCode,
  type AboutYou,
  type LearnedHabit,
  type KnownRoutine,
  type MemoryView,
  type ReflectionNote,
  type ReflectionView,
} from "~/lib/api";
import { fill, formatDate, formatDuration, formatNumber, formatPercent } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

// The About page: what he was told to keep and what he noticed, built on this computer with
// no model and no network. Only the person's own answers and app-order observations appear;
// no conversation text, screen content or captured media ever reaches this page.

const { lang, t } = useI18n();

// `null` while the read is in flight, so an empty list is the empty state and not "loading".
const about = ref<AboutYou | null>(null);
const loadFailed = ref(false);
const forgetting = ref<number | null>(null);
const forgetError = ref<string | null>(null);

// The nightly reflection state (D-063): notes written by a local model only.
const reflection = ref<ReflectionView | null>(null);
const reflectionFailed = ref(false);
const reflectionError = ref<string | null>(null);
const reflectionNote = ref<string | null>(null);
const reflectionBusy = ref(false);
const editingId = ref<number | null>(null);
const editText = ref("");

/** The friendly name of a trick; the internal snake_case id never reaches the page. */
function trickName(id: string): string {
  return t.value.train.tricks[id] ?? t.value.common.unknown;
}

/** A cue as a person reads it: a built-in cue's id is shown by the trick's friendly name. */
function cueLabel(value: string): string {
  return t.value.train.tricks[value] ?? value;
}

const togetherLine = computed(() => {
  const value = about.value?.together;
  if (!value) return "";
  return fill(t.value.about.together, {
    days: formatNumber(lang.value, value.days),
    sessions: formatNumber(lang.value, value.sessions),
    pets: formatNumber(lang.value, value.pets),
    names: formatNumber(lang.value, value.name_calls),
  });
});

/** How the person answered offers about one noticed habit, in one plain sentence. */
function habitAnswer(habit: LearnedHabit): string {
  if (habit.standing_yes) return t.value.about.habitStandingYes;
  if (habit.never) return t.value.about.habitNever;
  if (habit.accepted > 0 || habit.declined > 0) {
    return fill(t.value.about.habitAnswers, {
      yes: formatNumber(lang.value, habit.accepted),
      no: formatNumber(lang.value, habit.declined),
    });
  }
  return t.value.about.habitNoAnswers;
}

/** A saved routine's replay history and the person's standing answer, as plain sentences. */
function routineStatus(routine: KnownRoutine): string {
  const parts: string[] = [];
  if (routine.runs > 0) {
    parts.push(
      fill(t.value.about.routineRuns, {
        runs: formatNumber(lang.value, routine.runs),
        ok: formatNumber(lang.value, routine.successes),
        failed: formatNumber(lang.value, routine.failures),
      }),
    );
    if (routine.last_run !== null) {
      const seconds = Math.max(0, Math.floor(Date.now() / 1000 - routine.last_run));
      parts.push(fill(t.value.about.routineLastRun, { age: formatDuration(lang.value, seconds) }));
    }
  } else {
    parts.push(t.value.about.routineNever);
  }
  if (routine.standing_yes) parts.push(t.value.about.routineStandingYes);
  if (routine.never) parts.push(t.value.about.routineNeverOffered);
  return parts.join(" · ");
}

/** The confidence word in the reader's language; an unknown word reads as the lowest. */
function confidenceLabel(value: string): string {
  const words = t.value.about.reflection.confidence;
  return Object.hasOwn(words, value) ? (words[value] ?? words.low ?? "") : (words.low ?? "");
}

/** How long ago a note was last written or reinforced, in the reader's units. */
function noteAge(note: ReflectionNote): string {
  const seconds = Math.max(0, Math.floor(Date.now() / 1000 - note.updated_at));
  return fill(t.value.about.reflection.notedAgo, { age: formatDuration(lang.value, seconds) });
}

const lastReviewedLine = computed(() => {
  const at = reflection.value?.last_run_at;
  if (at === null || at === undefined) return "";
  const seconds = Math.max(0, Math.floor(Date.now() / 1000 - at));
  return fill(t.value.about.reflection.lastReviewed, { age: formatDuration(lang.value, seconds) });
});

function reloadReflection(): void {
  reflectionFailed.value = false;
  api
    .reflectionState()
    .then((value) => {
      reflection.value = value;
    })
    .catch(() => {
      reflectionFailed.value = true;
    });
}

onMounted(() => {
  api
    .aboutYou()
    .then((value) => {
      about.value = value;
      loadFailed.value = false;
    })
    .catch(() => {
      loadFailed.value = true;
    });
  reloadReflection();
});

function toggleReflection(event: Event): void {
  const input = event.target as HTMLInputElement;
  const on = input.checked;
  reflectionError.value = null;
  reflectionNote.value = null;
  api
    .reflectionSetEnabled(on)
    .then((value) => {
      reflection.value = value;
    })
    .catch((e) => {
      reflectionError.value = errorCode(e);
      input.checked = reflection.value?.enabled ?? false;
    });
}

function chooseModel(event: Event): void {
  const select = event.target as HTMLSelectElement;
  const model = select.value;
  reflectionError.value = null;
  reflectionNote.value = null;
  api
    .reflectionSetModel(model)
    .then((value) => {
      reflection.value = value;
    })
    .catch((e) => {
      reflectionError.value = errorCode(e);
      select.value = reflection.value?.model ?? "";
    });
}

function reviewDay(): void {
  if (reflectionBusy.value || !reflection.value) return;
  reflectionBusy.value = true;
  reflectionError.value = null;
  reflectionNote.value = null;
  api
    .reflectionRun()
    .then((value) => {
      reflection.value = value;
      const added = value.last_run_added ?? 0;
      reflectionNote.value =
        added > 0
          ? fill(t.value.about.reflection.reviewed, { added: formatNumber(lang.value, added) })
          : t.value.about.reflection.nothingNew;
    })
    .catch((e) => {
      reflectionError.value = errorCode(e);
    })
    .finally(() => {
      reflectionBusy.value = false;
    });
}

function startEdit(note: ReflectionNote): void {
  editingId.value = note.id;
  editText.value = note.text;
  reflectionError.value = null;
  reflectionNote.value = null;
}

function cancelEdit(): void {
  editingId.value = null;
  editText.value = "";
}

function saveEdit(note: ReflectionNote): void {
  const text = editText.value.trim();
  if (!text || reflectionBusy.value) return;
  reflectionBusy.value = true;
  reflectionError.value = null;
  reflectionNote.value = null;
  api
    .reflectionEditNote(note.id, text)
    .then((value) => {
      reflection.value = value;
      editingId.value = null;
      editText.value = "";
      reflectionNote.value = t.value.about.reflection.edited;
    })
    .catch((e) => {
      reflectionError.value = errorCode(e);
    })
    .finally(() => {
      reflectionBusy.value = false;
    });
}

function forgetNote(note: ReflectionNote): void {
  if (reflectionBusy.value) return;
  reflectionBusy.value = true;
  reflectionError.value = null;
  reflectionNote.value = null;
  api
    .reflectionForgetNote(note.id)
    .then((value) => {
      reflection.value = value;
      if (editingId.value === note.id) cancelEdit();
      reflectionNote.value = t.value.about.reflection.forgotten;
    })
    .catch((e) => {
      reflectionError.value = errorCode(e);
    })
    .finally(() => {
      reflectionBusy.value = false;
    });
}

function forgetMemory(memory: MemoryView): void {
  if (forgetting.value !== null) return;
  forgetError.value = null;
  forgetting.value = memory.id;
  api
    .memoryForget(memory.id)
    .then(() => {
      // A successful call means the memory is gone (or was already gone): show it that way.
      if (about.value) {
        about.value = { ...about.value, memories: about.value.memories.filter((row) => row.id !== memory.id) };
      }
    })
    .catch(() => {
      forgetError.value = t.value.about.forgetFailed;
    })
    .finally(() => {
      forgetting.value = null;
    });
}
</script>

<template>
  <header class="page-head">
    <h1>{{ t.about.title }}</h1>
    <p class="muted">{{ t.about.intro }}</p>
    <p v-if="togetherLine" class="muted small together">{{ togetherLine }}</p>
  </header>

  <section v-if="loadFailed && about === null" class="card">
    <p role="alert" class="warn">{{ t.about.loadFailed }}</p>
  </section>
  <p v-else-if="about === null" class="muted">{{ t.common.loading }}</p>

  <template v-else>
    <section class="card about-memories">
      <h2>{{ t.about.memories }}</h2>
      <p class="muted small why">{{ t.about.memoriesWhy }}</p>
      <p v-if="about.memories.length === 0" class="muted">{{ t.about.memoriesEmpty }}</p>
      <ul v-else class="memories">
        <li v-for="memory in about.memories" :key="memory.id">
          <span class="memory-text" dir="auto">{{ memory.text }}</span>
          <span class="muted small">{{ formatDate(lang, memory.ts) }}</span>
          <button
            type="button"
            class="link forget"
            :disabled="forgetting === memory.id"
            :aria-label="`${t.about.forget}: ${memory.text}`"
            @click="forgetMemory(memory)"
          >
            {{ t.about.forget }}
          </button>
        </li>
      </ul>
      <p v-if="forgetError" role="alert" class="warn">{{ forgetError }}</p>
    </section>

    <section class="card about-reflection">
      <h2>{{ t.about.reflection.title }}</h2>
      <p class="muted small why">{{ t.about.reflection.intro }}</p>
      <p v-if="reflectionFailed" role="alert" class="warn">{{ t.about.reflection.loadFailed }}</p>
      <p v-if="reflection === null && !reflectionFailed" class="muted">{{ t.common.loading }}</p>
      <template v-if="reflection !== null">
        <p class="muted small local-only">{{ t.about.reflection.localOnly }}</p>
        <div class="reflection-controls">
          <label class="reflection-toggle">
            <input
              type="checkbox"
              :checked="reflection.enabled"
              :disabled="reflectionBusy || reflection.running"
              @change="toggleReflection"
            />
            <span>{{ t.about.reflection.nightly }}</span>
          </label>
          <label v-if="reflection.models.length > 0" class="reflection-model">
            <span class="muted small">{{ t.about.reflection.model }}</span>
            <select
              :value="reflection.model ?? ''"
              :disabled="reflectionBusy || reflection.running"
              :aria-label="t.about.reflection.model"
              @change="chooseModel"
            >
              <option v-for="name in reflection.models" :key="name" :value="name" dir="auto">{{ name }}</option>
            </select>
          </label>
          <button
            type="button"
            class="review-day"
            :disabled="reflectionBusy || reflection.running || !!reflection.blocker"
            @click="reviewDay"
          >
            {{ reflectionBusy || reflection.running ? t.about.reflection.reviewing : t.about.reflection.review }}
          </button>
          <button type="button" class="link refresh-reflection" :disabled="reflectionBusy || reflection.running" @click="reloadReflection">
            {{ t.common.refresh }}
          </button>
        </div>
        <p v-if="reflection.blocker" class="muted small reflection-blocker">
          {{ t.errors[reflection.blocker] ?? t.errors.internal }}
        </p>
        <p v-if="reflectionNote" class="muted small reflection-note" role="status">{{ reflectionNote }}</p>
        <p v-if="reflectionError" role="alert" class="warn">{{ t.errors[reflectionError] ?? t.errors.internal }}</p>
        <p v-if="reflection.notes.length === 0" class="muted">{{ t.about.reflection.empty }}</p>
        <ul v-else class="reflection-notes">
          <li v-for="note in reflection.notes" :key="note.id">
            <template v-if="editingId === note.id">
              <textarea v-model="editText" maxlength="240" rows="2" :aria-label="t.about.reflection.editLabel" dir="auto"></textarea>
              <span class="note-actions">
                <button type="button" :disabled="reflectionBusy || reflection.running || !editText.trim()" @click="saveEdit(note)">
                  {{ t.common.save }}
                </button>
                <button type="button" class="link" @click="cancelEdit">{{ t.common.cancel }}</button>
              </span>
            </template>
            <template v-else>
              <span class="note-text" dir="auto">{{ note.text }}</span>
              <span class="muted small note-evidence" dir="auto">{{ t.about.reflection.evidence }}: {{ note.evidence }}</span>
              <span class="muted small note-meta">{{ confidenceLabel(note.confidence) }} · {{ noteAge(note) }}</span>
              <span class="note-actions">
                <button
                  type="button"
                  class="link"
                  :disabled="reflectionBusy || reflection.running"
                  :aria-label="`${t.about.reflection.edit}: ${note.text}`"
                  @click="startEdit(note)"
                >
                  {{ t.about.reflection.edit }}
                </button>
                <button
                  type="button"
                  class="link"
                  :disabled="reflectionBusy || reflection.running"
                  :aria-label="`${t.about.forget}: ${note.text}`"
                  @click="forgetNote(note)"
                >
                  {{ t.about.forget }}
                </button>
              </span>
            </template>
          </li>
        </ul>
        <p v-if="lastReviewedLine" class="muted small last-reviewed">{{ lastReviewedLine }}</p>
      </template>
    </section>

    <section class="card about-habits">
      <h2>{{ t.about.habits }}</h2>
      <p class="muted small why">{{ t.about.habitsWhy }}</p>
      <p v-if="about.habits.length === 0" class="muted">{{ t.about.habitsEmpty }}</p>
      <ul v-else class="known">
        <li v-for="habit in about.habits" :key="habit.key">
          <span class="cue habit-apps" dir="auto">{{ habit.apps.join(" → ") }}</span>
          <span class="muted small">
            {{
              fill(t.about.habitsSeen, {
                times: formatNumber(lang, habit.times),
                days: formatNumber(lang, habit.days),
              })
            }}
          </span>
          <span class="muted small habit-answer">{{ habitAnswer(habit) }}</span>
        </li>
      </ul>
    </section>

    <section class="card about-routines">
      <h2>{{ t.about.routines }}</h2>
      <p class="muted small why">{{ t.about.routinesWhy }}</p>
      <p v-if="about.routines.length === 0" class="muted">{{ t.about.routinesEmpty }}</p>
      <ul v-else class="known">
        <li v-for="routine in about.routines" :key="routine.id">
          <span class="grow">
            <strong dir="auto">{{ routine.name }}</strong>
            <p class="muted small">
              {{ fill(t.about.routineSteps, { steps: formatNumber(lang, routine.steps) }) }}
              <span dir="auto">{{ routine.apps.join(" → ") }}</span>
            </p>
          </span>
          <span class="muted small routine-status">{{ routineStatus(routine) }}</span>
        </li>
      </ul>
    </section>

    <section class="card about-taught">
      <h2>{{ t.about.taught }}</h2>
      <p class="muted small why">{{ t.about.taughtWhy }}</p>
      <p v-if="about.taught.length === 0" class="muted">{{ t.about.taughtEmpty }}</p>
      <ul v-else class="known">
        <li v-for="word in about.taught" :key="`${word.cue}:${word.trick}`">
          <span class="taught-line" dir="auto">
            {{ fill(t.about.taughtLine, { cue: cueLabel(word.cue), trick: trickName(word.trick) }) }}
          </span>
          <span class="strength">{{ fill(t.about.taughtStrength, { percent: formatPercent(lang, word.strength) }) }}</span>
        </li>
      </ul>
    </section>

    <section class="card about-privacy">
      <p class="muted small">{{ t.about.privacy }}</p>
    </section>
  </template>
</template>
