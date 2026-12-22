<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watchEffect } from "vue";
import { api, type NoticesView, type PendingMcpCall } from "~/lib/api";
import { direction, formatNumber } from "~/lib/i18n";
import { initialize, useI18n } from "~/composables/useI18n";

type NavItem = { to: string; label: string; badge?: number };
type NavGroup = { label: string; items: NavItem[] };

const route = useRoute();
const { lang, t } = useI18n();

const unread = ref(0);
const pendingCalls = ref<PendingMcpCall[]>([]);
const answeringCall = ref(false);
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

// Twelve destinations, read in three groups: the time you spend with him, what he reaches
// on the desktop, and the paid and account pages. The links and their order are unchanged.
const nav = computed<NavGroup[]>(() => [
  {
    label: t.value.navGroups.together,
    items: [
      { to: "/", label: t.value.nav.home },
      { to: "/notices", label: t.value.nav.notices, badge: unread.value },
      { to: "/talk", label: t.value.nav.talk },
      { to: "/train", label: t.value.nav.train },
      { to: "/journal", label: t.value.nav.journal },
      { to: "/about", label: t.value.nav.about },
    ],
  },
  {
    label: t.value.navGroups.desktop,
    items: [
      { to: "/senses", label: t.value.nav.senses },
      { to: "/skills", label: t.value.nav.skills },
      { to: "/workflows", label: t.value.nav.workflows },
      { to: "/apps", label: t.value.nav.apps },
    ],
  },
  {
    label: t.value.navGroups.models,
    items: [
      { to: "/models", label: t.value.nav.models },
      { to: "/account", label: t.value.nav.account },
      { to: "/settings", label: t.value.nav.settings },
    ],
  },
]);

const isActive = (to: string) => route.path === to;

/** A small, original line icon for each sidebar destination (no text, purely decorative). */
const ICONS: Record<string, string> = {
  "/": "M3 11.5 12 4l9 7.5M5.5 10.5V20h5v-5.5h3V20h5v-9.5",
  "/notices": "M6 17h12l-1.4-2.2V10a4.6 4.6 0 0 0-9.2 0v4.8L6 17Zm4 3a2.2 2.2 0 0 0 4 0",
  "/talk": "M4 5.5h16v10.5H9.5L4 19.5V5.5Z M8 9h8 M8 12.5h5",
  "/train": "M5 5.5h10.5a3.5 3.5 0 0 1 3.5 3.5v9.5H8.5A3.5 3.5 0 0 1 5 15V5.5Z M9 9.5h6 M9 13h4",
  "/journal": "M6.5 4h11v16h-11z M9.5 8h5 M9.5 12h5 M9.5 16h3",
  "/about": "M12 20s-7-4.2-7-9.5A4 4 0 0 1 12 7a4 4 0 0 1 7 3.5C19 15.8 12 20 12 20Z M12 7V4.5",
  "/senses": "M2.5 12s3.7-6 9.5-6 9.5 6 9.5 6-3.7 6-9.5 6-9.5-6-9.5-6Z M12 9.2a2.8 2.8 0 1 0 0 5.6 2.8 2.8 0 0 0 0-5.6Z",
  "/skills": "M12 3.5 14.3 9l5.7 2.5-5.7 2.5L12 19.5 9.7 14 4 11.5 9.7 9 12 3.5Z",
  "/workflows": "M5 5.5h5.5v4.5H5z M13.5 14h5.5v4.5h-5.5z M7.8 10v4h5.7",
  "/apps": "M9.5 14.5 14.5 9.5 M8 11l-2.2 2.2a3 3 0 0 0 4.2 4.2L12.2 15 M16 13l2.2-2.2a3 3 0 0 0-4.2-4.2L11.8 9",
  "/models": "M8 8h8v8H8z M10 4.5V7 M14 4.5V7 M10 17v2.5 M14 17v2.5 M4.5 10H7 M4.5 14H7 M17 10h2.5 M17 14h2.5",
  "/account": "M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8Z M4.5 20a7.5 7.5 0 0 1 15 0",
  "/settings": "M12 9.2a2.8 2.8 0 1 0 0 5.6 2.8 2.8 0 0 0 0-5.6Z M19.2 13.4a7.7 7.7 0 0 0 0-2.8l2-1.5-2-3.5-2.4.9a7.5 7.5 0 0 0-2.4-1.4L14 2.5h-4l-.4 2.6a7.5 7.5 0 0 0-2.4 1.4l-2.4-.9-2 3.5 2 1.5a7.7 7.7 0 0 0 0 2.8l-2 1.5 2 3.5 2.4-.9a7.5 7.5 0 0 0 2.4 1.4l.4 2.6h4l.4-2.6a7.5 7.5 0 0 0 2.4-1.4l2.4.9 2-3.5-2-1.5Z",
};

function icon(to: string): string {
  return ICONS[to] ?? "";
}

// The document follows the interface language: right-to-left for Persian, and the app's
// name in the window title, exactly as the React shell did.
watchEffect(() => {
  if (!import.meta.client) return;
  document.documentElement.lang = lang.value;
  document.documentElement.dir = direction(lang.value);
  document.title = t.value.appName;
});

// A call that needs consent is shown on every page, because the model may ask while the
// person is looking at Talk, Notices or anywhere else. It never runs until they answer.
async function loadPendingCalls(): Promise<void> {
  try {
    const calls = await (api.mcpPendingCalls?.() ?? Promise.resolve<PendingMcpCall[]>([]));
    pendingCalls.value = Array.isArray(calls) ? calls : [];
  } catch {
    // The next poll tries again; the turn simply waits.
  }
}

async function answerCall(allow: boolean): Promise<void> {
  const call = pendingCalls.value[0];
  if (!call || answeringCall.value) return;
  answeringCall.value = true;
  try {
    const calls = await api.mcpAnswerCall(call.id, allow);
    pendingCalls.value = Array.isArray(calls) ? calls : pendingCalls.value.filter((item) => item.id !== call.id);
  } catch {
    await loadPendingCalls();
  } finally {
    answeringCall.value = false;
  }
}

// A self-scheduling timeout, not an interval: the account page's own poll is the interval in
// this shell, and one shared badge must not look like a second account poll.
function schedulePoll(): void {
  timer = window.setTimeout(async () => {
    await Promise.all([loadUnread(), loadPendingCalls()]);
    if (timer !== undefined) schedulePoll();
  }, 2000);
}

onMounted(() => {
  if (!import.meta.client) return;
  initialize();
  void loadUnread();
  void loadPendingCalls();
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
      <div class="brand">
        <span class="brand-mark" aria-hidden="true">
          <!-- His own face: a retriever's floppy ears, eyes and muzzle, cut out to the amber
               ground. The mark replaces the generic paw the panel started with. -->
          <svg viewBox="0 0 24 24" focusable="false">
            <g fill="currentColor">
              <path d="M8.4 5.4C6.2 5.6 4.7 7.8 4.4 10.8c-.2 2.6.5 4.4 1.8 4.8 1.1.3 2.1-.4 2.6-1.7.4-1 .5-2.3.6-3.7.1-1.7.1-3.3-.1-4.1-.1-.5-.4-.8-.9-.7Z" />
              <path d="M15.6 5.4c2.2.2 3.7 2.4 4 5.4.2 2.6-.5 4.4-1.8 4.8-1.1.3-2.1-.4-2.6-1.7-.4-1-.5-2.3-.6-3.7-.1-1.7-.1-3.3.1-4.1.1-.5.4-.8.9-.7Z" />
              <path d="M12 3.6c-3 0-5.5 2.2-5.5 5.6 0 1.5.2 3 .7 4.3.8 2.2 2.6 3.9 4.8 3.9s4-1.7 4.8-3.9c.5-1.3.7-2.8.7-4.3 0-3.4-2.5-5.6-5.5-5.6Z" />
            </g>
            <g class="mark-cut">
              <ellipse cx="9.9" cy="9.3" rx="0.72" ry="0.82" />
              <ellipse cx="14.1" cy="9.3" rx="0.72" ry="0.82" />
              <ellipse cx="12" cy="13.9" rx="3" ry="2.1" />
            </g>
            <path d="M12 12.5c.85 0 1.45.5 1.45 1.12 0 .62-.65 1.2-1.45 1.2s-1.45-.58-1.45-1.2c0-.62.6-1.12 1.45-1.12Z" fill="currentColor" />
            <path d="M12 14.8v.7M12 15.5c-.35.45-.85.6-1.35.45M12 15.5c.35.45.85.6 1.35.45" stroke="currentColor" stroke-width="0.42" stroke-linecap="round" fill="none" />
          </svg>
        </span>
        <span class="brand-name">{{ t.appName }}</span>
      </div>
      <template v-for="group in nav" :key="group.label">
        <div class="nav-group">{{ group.label }}</div>
        <NuxtLink
          v-for="item in group.items"
          :key="item.to"
          :to="item.to"
          class="nav"
          :class="{ active: isActive(item.to) }"
          :aria-current="isActive(item.to) ? 'page' : undefined"
        >
          <svg class="nav-icon" viewBox="0 0 24 24" aria-hidden="true" focusable="false">
            <path :d="icon(item.to)" />
          </svg>
          <span class="nav-label">{{ item.label }}</span>
          <span v-if="item.badge" class="badge">{{ formatNumber(lang, item.badge) }}</span>
        </NuxtLink>
      </template>
    </nav>
    <main class="content">
      <McpApproval v-if="pendingCalls[0]" :call="pendingCalls[0]" :busy="answeringCall" @answer="answerCall" />
      <slot />
    </main>
  </div>
</template>
