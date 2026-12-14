<script setup lang="ts">
import { computed, onMounted, watchEffect } from "vue";
import { direction } from "~/lib/i18n";
import { initialize, useI18n } from "~/composables/useI18n";

const route = useRoute();
const { lang, t } = useI18n();

const nav = computed(() => [
  { to: "/", label: t.value.nav.home },
  { to: "/talk", label: t.value.nav.talk },
  { to: "/train", label: t.value.nav.train },
  { to: "/journal", label: t.value.nav.journal },
  { to: "/skills", label: t.value.nav.skills },
  { to: "/models", label: t.value.nav.models },
  { to: "/account", label: t.value.nav.account },
  { to: "/settings", label: t.value.nav.settings },
]);

const isActive = (to: string) => route.path === to;

// The document follows the interface language: right-to-left for Persian, and the app's
// name in the window title, exactly as the React shell did.
watchEffect(() => {
  if (!import.meta.client) return;
  document.documentElement.lang = lang.value;
  document.documentElement.dir = direction(lang.value);
  document.title = t.value.appName;
});

onMounted(() => {
  if (import.meta.client) initialize();
});
</script>

<template>
  <div class="shell">
    <nav class="sidebar" :aria-label="t.appName">
      <div class="brand">{{ t.appName }}</div>
      <NuxtLink
        v-for="item in nav"
        :key="item.to"
        :to="item.to"
        class="nav"
        :class="{ active: isActive(item.to) }"
        :aria-current="isActive(item.to) ? 'page' : undefined"
      >
        {{ item.label }}
      </NuxtLink>
    </nav>
    <main class="content">
      <slot />
    </main>
  </div>
</template>
