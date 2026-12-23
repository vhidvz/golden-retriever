<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { api, type Language, type SetupInfo } from "~/lib/api";
import { fill, isolate } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

const LANGUAGES: Array<{ code: Language; label: string }> = [
  { code: "en", label: "English" },
  { code: "fa", label: "فارسی" },
];

const { lang, t, setLanguage } = useI18n();
const info = ref<SetupInfo | null>(null);
const dogError = ref(false);

/** The sentence for a known invalid reason; the raw reason code never reaches the person. */
const paymentSetupDetail = computed(() => {
  const setup = info.value?.payment_gateway;
  if (setup?.state !== "invalid") return null;
  return t.value.settings.setupReason[setup.reason] ?? null;
});

async function toggleDog(event: Event): Promise<void> {
  const input = event.target as HTMLInputElement;
  const wanted = input.checked;
  dogError.value = false;
  try {
    const saved = await api.setShowDesktopDog(wanted);
    if (info.value) info.value.show_desktop_dog = saved;
  } catch {
    dogError.value = true;
    input.checked = info.value?.show_desktop_dog ?? !wanted;
  }
}

onMounted(() => {
  api
    .setupInfo()
    .then((value) => {
      info.value = value;
    })
    .catch(() => {});
});
</script>

<template>
  <header class="page-head">
    <h1>{{ t.settings.title }}</h1>
  </header>

  <section class="card">
    <h2>{{ t.settings.language }}</h2>
    <div class="actions" role="radiogroup" :aria-label="t.settings.language">
      <button
        v-for="language in LANGUAGES"
        :key="language.code"
        role="radio"
        :aria-checked="language.code === lang"
        :class="{ active: language.code === lang }"
        @click="setLanguage(language.code)"
      >
        {{ language.label }}
      </button>
    </div>
  </section>

  <section v-if="info" class="card">
    <h2>{{ t.settings.desktopDog }}</h2>
    <label class="field-row">
      <input type="checkbox" :checked="info.show_desktop_dog" @change="toggleDog" />
      {{ t.settings.desktopDogShow }}
    </label>
    <p class="muted small">{{ t.settings.desktopDogHint }}</p>
    <p v-if="dogError" role="alert" class="warn small">{{ t.settings.desktopDogError }}</p>
    <p class="muted small">{{ t.settings.credits }}</p>
  </section>

  <section v-if="info" class="card">
    <h2>{{ t.settings.connections }}</h2>
    <dl class="facts">
      <dt>{{ t.settings.modelGateway }}</dt>
      <dd>{{ t.settings.setup[info.model_gateway.state] }}</dd>
      <dt>{{ t.settings.paymentGateway }}</dt>
      <dd>{{ t.settings.setup[info.payment_gateway.state] }}</dd>
      <dt>{{ t.settings.identity }}</dt>
      <dd>{{ t.settings.setup[info.identity.state] }}</dd>
    </dl>
    <p v-if="paymentSetupDetail" class="warn small">{{ paymentSetupDetail }}</p>
    <p class="muted small">
      {{ fill(t.settings.settingsFile, { path: isolate(info.settings_file) }) }}
      <template v-if="!info.settings_file_exists">{{ t.settings.settingsFileMissing }}</template>
    </p>
  </section>
</template>
