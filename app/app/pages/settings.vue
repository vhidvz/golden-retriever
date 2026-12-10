<script setup lang="ts">
import { onMounted, ref } from "vue";
import { api, type Language, type SetupInfo } from "~/lib/api";
import { fill } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

const LANGUAGES: Array<{ code: Language; label: string }> = [
  { code: "en", label: "English" },
  { code: "fa", label: "فارسی" },
];

const { lang, t, setLanguage } = useI18n();
const info = ref<SetupInfo | null>(null);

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
    <h2>{{ t.settings.connections }}</h2>
    <dl class="facts">
      <dt>{{ t.settings.modelGateway }}</dt>
      <dd>{{ t.settings.setup[info.model_gateway.state] }}</dd>
      <dt>{{ t.settings.paymentGateway }}</dt>
      <dd>{{ t.settings.setup[info.payment_gateway.state] }}</dd>
    </dl>
    <p class="muted small" dir="auto">
      {{ fill(t.settings.settingsFile, { path: info.settings_file }) }}
      <template v-if="!info.settings_file_exists">{{ t.settings.settingsFileMissing }}</template>
    </p>
  </section>
</template>
