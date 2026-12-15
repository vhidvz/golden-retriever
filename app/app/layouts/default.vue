<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watchEffect } from "vue";
import { api, type NoticesView } from "~/lib/api";
import { direction, formatNumber } from "~/lib/i18n";
import { initialize, useI18n } from "~/composables/useI18n";

type NavItem = { to: string; label: string; badge?: number };

const route = useRoute();
const { lang, t } = useI18n();

const unread = ref(0);
let timer: number | undefined;

// The badge is a convenience: a missing read (a test's mock, an older bridge) or a failed
// one leaves it as it was, and the page itself shows the cards.
async function loadUnread(): Promise<void> {
  try {
    const view = await (api.noticesList?.() ?? Promise.resolve<NoticesView | null>(null));
    if (view) unread.value = view.unread;
  } catch {
    // The next poll tries again.
  }
}

const nav = computed<NavItem[]>(() => [
  { to: "/", label: t.value.nav.home },
  { to: "/notices", label: t.value.nav.notices, badge: unread.value },
  { to: "/talk", label: t.value.nav.talk },
  { to: "/train", label: t.value.nav.train },
  { to: "/journal", label: t.value.nav.journal },
  { to: "/senses", label: t.value.nav.senses },
  { to: "/skills", label: t.value.nav.skills },
  { to: "/apps", label: t.value.nav.apps },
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

// A self-scheduling timeout, not an interval: the account page's own poll is the interval in
// this shell, and one shared badge must not look like a second account poll.
function schedulePoll(): void {
  timer = window.setTimeout(async () => {
    await loadUnread();
    if (timer !== undefined) schedulePoll();
  }, 2000);
}

onMounted(() => {
  if (!import.meta.client) return;
  initialize();
  void loadUnread();
  schedulePoll();
});

onUnmounted(() => {
  if (timer !== undefined) {
    window.clearTimeout(timer);
    timer = undefined;
  }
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
        {{ item.label }}<span v-if="item.badge" class="badge">{{ formatNumber(lang, item.badge) }}</span>
      </NuxtLink>
    </nav>
    <main class="content">
      <slot />
    </main>
  </div>
</template>
