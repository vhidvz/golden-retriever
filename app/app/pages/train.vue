<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import {
  api,
  errorCode,
  type FeedbackKind,
  type LifeStatus,
  type MemoryView,
  type TrainingState,
} from "~/lib/api";
import { fill, formatDuration, formatNumber, formatPercent } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

// The five kinds of feedback this page gives; the Talk keeps a shorter set for a live turn.
const FEEDBACK_KINDS: FeedbackKind[] = ["praise", "treat", "correct", "quiet", "stop"];

const { lang, t } = useI18n();

const training = ref<TrainingState | null>(null);
// `null` while the read is in flight, so an empty list is the empty state and not "loading".
const memories = ref<MemoryView[] | null>(null);
const status = ref<LifeStatus | null>(null);

const loadFailed = ref(false);
const memoriesFailed = ref(false);
const name = ref("");
const nameError = ref<string | null>(null);
const trick = ref("");
const cue = ref("");
const busy = ref(false);
const teachNote = ref<string | null>(null);
const teachError = ref<string | null>(null);
const feedbackNote = ref<string | null>(null);
const feedbackError = ref<string | null>(null);
const wordError = ref<string | null>(null);
const memoriesError = ref<string | null>(null);

const tricks = computed(() => training.value?.tricks ?? []);
const tricksById = computed(() => new Map(tricks.value.map((choice) => [choice.id, choice])));
const known = computed(() => training.value?.known ?? []);
const chosenTrick = computed(() => tricksById.value.get(trick.value) ?? null);
const currentName = computed(() => status.value?.state.name ?? null);

/**
 * The friendly name of a trick, from the dictionary and then the command's own name. The
 * internal snake_case id is never shown, so an unknown id reads as "unknown" rather than the
 * token.
 */
function trickName(id: string): string {
  return t.value.train.tricks[id] ?? tricksById.value.get(id)?.name ?? t.value.common.unknown;
}

/**
 * A cue as a person reads it: the built-in cues arrive as the trick's snake_case id, so they
 * are shown by their friendly name; a taught cue is the person's own words and is shown as
 * typed.
 */
function cueLabel(value: string): string {
  const builtin = tricksById.value.get(value);
  return builtin ? trickName(builtin.id) : value;
}

function sourceName(source: string): string {
  return t.value.train.sources[source] ?? t.value.common.unknown;
}

function languageName(code: string): string {
  return t.value.train.languages[code] ?? t.value.common.unknown;
}

function memorySourceName(source: string): string {
  return t.value.train.memorySources[source] ?? t.value.common.unknown;
}

/** The memory's age in the reader's units, with its language and how he came by it. */
function memoryMeta(memory: MemoryView): string {
  const seconds = Math.max(0, Math.floor(Date.now() / 1000 - memory.ts));
  return fill(t.value.train.memoryMeta, {
    age: formatDuration(lang.value, seconds),
    language: languageName(memory.language),
    source: memorySourceName(memory.source),
  });
}

function load(): void {
  loadFailed.value = false;
  api
    .trainingState()
    .then((value) => {
      training.value = value;
    })
    .catch(() => {
      loadFailed.value = true;
    });
  memoriesFailed.value = false;
  api
    .memoriesList()
    .then((value) => {
      memories.value = value;
    })
    .catch(() => {
      // The section must leave "Loading…" and say the read failed; the rest stays usable.
      memoriesFailed.value = true;
    });
  // The name is a convenience: the rest of the page works when this read fails.
  api
    .lifeStatus()
    .then((value) => {
      status.value = value;
    })
    .catch(() => {});
}

onMounted(load);

function rename(): void {
  const next = name.value.trim();
  if (!next) return;
  nameError.value = null;
  api
    .rename(next)
    .then((value) => {
      status.value = value;
      name.value = "";
    })
    .catch((e) => {
      nameError.value = errorCode(e);
    });
}

/** Forgets a cue by its raw key; a taught cue returns to instinct. */
function forgetWord(rawCue: string): void {
  wordError.value = null;
  api
    .trainingForget(rawCue)
    .then((value) => {
      training.value = value;
    })
    .catch((e) => {
      wordError.value = errorCode(e);
    });
}

function useBuiltinCue(): void {
  if (chosenTrick.value) cue.value = chosenTrick.value.cue;
}

function teach(): void {
  const words = cue.value.trim();
  const chosen = trick.value;
  if (!words || !chosen) return;
  teachError.value = null;
  teachNote.value = null;
  busy.value = true;
  api
    .trainingTeach(words, chosen)
    .then((value) => {
      training.value = value;
      // Teaching stores the pairing, but praise and corrections act on the cue he last heard.
      // Hear the new cue now, so the next feedback reaches this pairing instead of nothing.
      return api.trainingHear(words).then(() => {
        teachNote.value = fill(t.value.train.taught, { cue: words, trick: trickName(chosen) });
        cue.value = "";
      });
    })
    .catch((e) => {
      // A failed hear means the feedback buttons are not armed, so do not claim the cue was
      // learned end to end; the words stay in the field for another try.
      teachError.value = errorCode(e);
    })
    .finally(() => {
      busy.value = false;
    });
}

/** Feedback trains within the core's window; the state is re-read so the list agrees. */
function giveFeedback(kind: FeedbackKind): void {
  feedbackError.value = null;
  api
    .trainingFeedback(kind)
    .then((outcome) => {
      const words = t.value.talk.heard[outcome.message] ?? t.value.talk.heard.unknown ?? "";
      const parts = [words];
      if (outcome.trick && outcome.strength !== null) {
        parts.push(
          fill(t.value.train.feedbackStrength, {
            trick: trickName(outcome.trick),
            percent: formatPercent(lang.value, outcome.strength),
          }),
        );
      }
      feedbackNote.value = parts.join(" · ");
      api
        .trainingState()
        .then((value) => {
          training.value = value;
        })
        .catch(() => {});
    })
    .catch((e) => {
      feedbackError.value = errorCode(e);
    });
}

function forgetMemory(memory: MemoryView): void {
  memoriesError.value = null;
  api
    .memoryForget(memory.id)
    .then((forgotten) => {
      if (forgotten && memories.value) {
        memories.value = memories.value.filter((row) => row.id !== memory.id);
      }
    })
    .catch((e) => {
      memoriesError.value = errorCode(e);
    });
}
</script>

<template>
  <header class="page-head">
    <h1>{{ t.train.title }}</h1>
    <p class="muted">{{ t.train.intro }}</p>
  </header>

  <section class="card">
    <h2>{{ t.train.name }}</h2>
    <p v-if="currentName" class="current-name">
      {{ fill(t.train.currentName, { name: currentName ?? "" }) }}
    </p>
    <form class="field-row name-form" @submit.prevent="rename">
      <label class="field">
        <span>{{ t.home.renameLabel }}</span>
        <input v-model="name" maxlength="40" dir="auto" />
      </label>
      <button type="submit" :disabled="!name.trim()">{{ t.home.rename }}</button>
    </form>
    <p v-if="nameError" role="alert" class="warn">{{ t.errors[nameError] ?? t.errors.internal }}</p>
  </section>

  <section class="card">
    <h2>{{ t.train.known }}</h2>
    <p v-if="loadFailed && !training" role="alert" class="warn">{{ t.train.loadFailed }}</p>
    <p v-else-if="!training" class="muted">{{ t.common.loading }}</p>
    <ul v-else class="known">
      <li v-for="word in known" :key="`${word.cue}:${word.trick}`">
        <span class="cue" dir="auto">{{ cueLabel(word.cue) }}</span>
        <span class="trick muted">{{ trickName(word.trick) }}</span>
        <span class="strength">{{ fill(t.train.strength, { percent: formatPercent(lang, word.strength) }) }}</span>
        <span class="source muted small">{{ sourceName(word.source) }}</span>
        <span class="counts muted small">
          {{ fill(t.train.counts, { rewards: formatNumber(lang, word.rewards), corrections: formatNumber(lang, word.corrections) }) }}
        </span>
        <button v-if="word.source !== 'instinct'" type="button" class="link forget" @click="forgetWord(word.cue)">
          {{ t.train.forget }}
        </button>
      </li>
    </ul>
    <p v-if="wordError" role="alert" class="warn">{{ t.errors[wordError] ?? t.errors.internal }}</p>
  </section>

  <section class="card">
    <h2>{{ t.train.teach }}</h2>
    <p class="muted">{{ t.train.teachIntro }}</p>
    <form class="teach" @submit.prevent="teach">
      <select v-model="trick" :aria-label="t.train.pickTrick">
        <option value="">{{ t.train.pickTrick }}</option>
        <option v-for="choice in tricks" :key="choice.id" :value="choice.id">{{ trickName(choice.id) }}</option>
      </select>
      <label class="field">
        <span>{{ t.train.cueLabel }}</span>
        <input v-model="cue" dir="auto" />
      </label>
      <button type="submit" :disabled="busy || !trick || !cue.trim()">{{ t.train.teachAction }}</button>
    </form>
    <p v-if="chosenTrick" class="muted small builtin">
      {{ fill(t.train.builtinCue, { cue: chosenTrick.cue }) }}
      <button type="button" class="link" @click="useBuiltinCue">{{ t.train.useBuiltin }}</button>
    </p>
    <p v-if="teachNote" class="muted small teach-note">{{ teachNote }}</p>
    <p v-if="teachError" role="alert" class="warn">{{ t.errors[teachError] ?? t.errors.internal }}</p>
  </section>

  <section class="card">
    <h2>{{ t.train.feedbackTitle }}</h2>
    <p class="muted">{{ t.train.feedbackIntro }}</p>
    <div class="feedback">
      <button v-for="kind in FEEDBACK_KINDS" :key="kind" type="button" @click="giveFeedback(kind)">
        {{ t.train.feedback[kind] }}
      </button>
    </div>
    <p v-if="feedbackNote" class="muted small feedback-note">{{ feedbackNote }}</p>
    <p v-if="feedbackError" role="alert" class="warn">{{ t.errors[feedbackError] ?? t.errors.internal }}</p>
  </section>

  <section class="card">
    <h2>{{ t.train.memories }}</h2>
    <p v-if="memoriesFailed" role="alert" class="warn">{{ t.train.memoriesFailed }}</p>
    <p v-else-if="memories === null" class="muted">{{ t.common.loading }}</p>
    <p v-else-if="memories.length === 0" class="muted">{{ t.train.noMemories }}</p>
    <ul v-else class="memories">
      <li v-for="memory in memories" :key="memory.id">
        <span class="memory-text" dir="auto">{{ memory.text }}</span>
        <span class="muted small">{{ memoryMeta(memory) }}</span>
        <button type="button" class="link forget" @click="forgetMemory(memory)">{{ t.train.forget }}</button>
      </li>
    </ul>
    <p v-if="memoriesError" role="alert" class="warn">{{ t.errors[memoriesError] ?? t.errors.internal }}</p>
  </section>
</template>
