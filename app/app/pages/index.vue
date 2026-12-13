<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { api, errorCode, type LifeAction, type LifeStatus, type Needs } from "~/lib/api";
import { fill, formatNumber, formatPercent } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

const NEED_KEYS: Array<keyof Needs> = ["hunger", "thirst", "fatigue", "boredom", "social", "itch", "stiffness"];
const CARE_ACTIONS = ["pet", "praise", "feed", "water", "play"] as const;

const { lang, t } = useI18n();

const status = ref<LifeStatus | null>(null);
const offline = ref(false);
const name = ref("");
const error = ref<string | null>(null);
let timer: number | undefined;

async function load(): Promise<void> {
  try {
    status.value = await api.lifeStatus();
    offline.value = false;
  } catch {
    offline.value = true;
  }
}

onMounted(() => {
  load();
  timer = window.setInterval(load, 2000);
});

onUnmounted(() => {
  if (timer !== undefined) window.clearInterval(timer);
});

async function act(action: LifeAction): Promise<void> {
  error.value = null;
  try {
    status.value = await api.lifeAction(action);
  } catch (e) {
    error.value = errorCode(e);
  }
}

async function rename(): Promise<void> {
  error.value = null;
  try {
    status.value = await api.rename(name.value);
    name.value = "";
  } catch (e) {
    error.value = errorCode(e);
  }
}

const activity = computed(() => {
  const state = status.value?.state;
  if (!state) return "";
  return t.value.activities[state.activity] ?? state.activity;
});

const asleep = computed(() => {
  const current = status.value;
  return !!current && (current.state.activity === "sleep" || current.asleep_by_user);
});

// The switches are controlled by the server's answer: a click flips the box natively, then
// the command's result is written back. Vue will not rewrite an unchanged `:checked` prop,
// so a failed command must put the box back explicitly, as React's controlled input did.
async function toggleQuiet(event: Event): Promise<void> {
  const input = event.target as HTMLInputElement;
  await act(input.checked ? "quiet_on" : "quiet_off");
  input.checked = status.value?.state.quiet ?? false;
}

async function togglePrivacy(event: Event): Promise<void> {
  const input = event.target as HTMLInputElement;
  await act(input.checked ? "privacy_on" : "privacy_off");
  input.checked = status.value?.state.privacy ?? false;
}
</script>

<template>
  <section v-if="offline && !status" class="card">
    <p role="alert">{{ t.common.offline }}</p>
    <button @click="load">{{ t.common.retry }}</button>
  </section>

  <p v-else-if="!status">{{ t.common.loading }}</p>

  <template v-else-if="status">
    <header class="page-head">
      <h1>{{ fill(t.home.title, { name: status.state.name, activity }) }}</h1>
      <p class="muted">
        {{
          fill(t.home.age, {
            days: formatNumber(lang, Math.floor(status.state.age_days)),
            stage: t.stages[status.state.stage] ?? status.state.stage,
          })
        }}
      </p>
      <p v-if="offline" role="alert" class="warn">{{ t.common.offline }}</p>
    </header>

    <section class="card">
      <h2>{{ t.home.needs }}</h2>
      <ul class="needs">
        <li v-for="key in NEED_KEYS" :key="key">
          <span>{{ t.needs[key] }}</span>
          <span class="meter">
            <meter
              :min="0"
              :max="1"
              :low="0.4"
              :high="0.7"
              :optimum="0"
              :value="status.needs[key]"
              :aria-label="t.needs[key]"
            />
            <span class="value">{{ formatPercent(lang, status.needs[key]) }}</span>
          </span>
        </li>
      </ul>
    </section>

    <section class="card">
      <h2>{{ t.home.actions }}</h2>
      <div class="actions">
        <button v-for="action in CARE_ACTIONS" :key="action" @click="act(action)">
          {{ t.actions[action] }}
        </button>
        <button @click="act(asleep ? 'wake' : 'sleep')">
          {{ asleep ? t.actions.wake : t.actions.sleep }}
        </button>
        <button v-if="status.show_desktop_dog" @click="act(status.state.hidden ? 'show' : 'hide')">
          {{ status.state.hidden ? t.actions.show : t.actions.hide }}
        </button>
      </div>
      <div class="toggles">
        <label>
          <input type="checkbox" :checked="status.state.quiet" @change="toggleQuiet" />
          {{ t.home.quiet }}
        </label>
        <label>
          <input type="checkbox" :checked="status.state.privacy" @change="togglePrivacy" />
          {{ t.home.privacy }}
        </label>
      </div>
      <form class="inline" @submit.prevent="rename">
        <input v-model="name" maxlength="40" :placeholder="t.home.renamePlaceholder" dir="auto" />
        <button type="submit" :disabled="!name.trim()">{{ t.home.rename }}</button>
      </form>
      <p v-if="error" role="alert" class="warn">{{ t.errors[error] ?? t.errors.internal }}</p>
    </section>

    <p class="muted small">{{ fill(t.home.dataDir, { path: status.data_dir }) }}</p>
  </template>
</template>
