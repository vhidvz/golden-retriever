<script setup lang="ts">
import { onMounted, onUnmounted, ref } from "vue";
import { api, errorCode, type Notice, type NoticesView, type WorkflowStep } from "~/lib/api";
import { fill, formatDuration, formatNumber } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

const { lang, t } = useI18n();

const view = ref<NoticesView | null>(null);
const loadFailed = ref(false);
const error = ref<string | null>(null);
const busy = ref(false);
// The polite region's text: a card's title when it first appears.
const announced = ref("");
let previous = new Set<string>();
let first = true;
let timer: number | undefined;

/** The one action a need card offers. */
const NEED_ACTION: Record<string, string> = { hunger: "feed", thirst: "water", boredom: "play", social: "pet", fatigue: "sleep" };

function needAction(notice: Notice): string {
  return NEED_ACTION[String(notice.data.need ?? "")] ?? "";
}

function actionLabel(action: string): string {
  return (t.value.actions as Record<string, string>)[action] ?? action;
}

function needText(notice: Notice): { title: string; body: string } {
  const need = String(notice.data.need ?? "");
  return (t.value.notices.need as Record<string, { title: string; body: string }>)[need] ?? { title: need, body: "" };
}

function skillName(skill: string): string {
  return t.value.skills.catalog[skill]?.name ?? skill;
}

function wouldText(skill: string, arguments_: unknown): string {
  const values: Record<string, string> = {};
  if (arguments_ && typeof arguments_ === "object") {
    for (const [key, value] of Object.entries(arguments_ as Record<string, unknown>)) values[key] = String(value ?? "");
  }
  return fill(t.value.skills.would[skill] ?? "", values);
}

function errorText(code: string): string {
  return t.value.skills.errors[code] ?? t.value.errors[code] ?? t.value.errors.internal ?? "";
}

/** The welcome-back digest in words: what waited by kind, and how many still wait (D-065). */
function digestLines(notice: Notice): string[] {
  const digest = notice.data.digest as Record<string, unknown> | undefined;
  if (!digest) return [];
  const welcome = t.value.notices.welcome;
  const kinds = ["need", "offer", "proposal", "result", "error"] as const;
  const parts: string[] = [];
  for (const kind of kinds) {
    const count = Number(digest[kind] ?? 0);
    if (!Number.isFinite(count) || count <= 0) continue;
    const forms = welcome.kinds[kind];
    if (!forms) continue;
    parts.push(fill(count === 1 ? forms.one : forms.other, { count: formatNumber(lang.value, count) }));
  }
  const lines: string[] = [];
  if (parts.length > 0) {
    lines.push(fill(welcome.digest, { summary: parts.join(lang.value === "fa" ? "، " : ", ") }));
  }
  const waiting = Number(digest.waiting ?? 0);
  if (Number.isFinite(waiting) && waiting > 0) {
    lines.push(fill(welcome.waiting, { count: formatNumber(lang.value, waiting) }));
  }
  return lines;
}

/** One semantic step in words, the same wording the Workflows page uses (D-066). */
function workflowStepText(step: WorkflowStep): string {
  const templates = t.value.workflows.stepKinds;
  switch (step.kind) {
    case "open_app":
      return fill(templates.open_app, { app: step.app });
    case "activate":
      return fill(templates.activate, { app: step.app, name: step.name });
    case "type_text":
      return fill(templates.type_text, { app: step.app, name: step.name });
    case "manual":
      return fill(templates.manual, { app: step.app, note: step.note });
  }
}

function workflowStoryboard(notice: Notice): string {
  const steps = Array.isArray(notice.data.steps) ? (notice.data.steps as WorkflowStep[]) : [];
  return steps.map(workflowStepText).join(lang.value === "fa" ? "، " : ", ");
}

function noticeTitle(notice: Notice): string {
  switch (notice.kind) {
    case "need":
      return needText(notice).title;
    case "proposal":
      return t.value.notices.proposal.title;
    case "result":
      return notice.data.ok ? t.value.notices.result.done : t.value.notices.result.failed;
    case "offer":
      return t.value.notices.offer.title;
    case "workflow_offer":
      return t.value.notices.workflowOffer.title;
    case "welcome_back":
      return t.value.notices.welcome.title;
    case "error":
    default:
      return t.value.notices.error.title;
  }
}

function noticeBody(notice: Notice): string {
  switch (notice.kind) {
    case "need":
      return needText(notice).body;
    case "proposal":
      return fill(t.value.notices.proposal.body, {
        would: wouldText(String(notice.data.skill ?? ""), notice.data.arguments),
      });
    case "result":
      return skillName(String(notice.data.skill ?? ""));
    case "offer":
      return fill(notice.data.his_idea ? t.value.notices.offer.hisIdea : t.value.notices.offer.yourRequest, {
        habit: String(notice.data.habit ?? ""),
        app: String(notice.data.app ?? ""),
      });
    case "workflow_offer":
      return fill(t.value.notices.workflowOffer.body, { steps: workflowStoryboard(notice) });
    case "welcome_back":
      return [t.value.notices.welcome.body, ...digestLines(notice)].join(" ");
    case "error":
    default:
      return errorText(String(notice.data.code ?? "")) || t.value.notices.error.body;
  }
}

function when(notice: Notice): string {
  const seconds = Math.max(0, Math.floor(Date.now() / 1000 - notice.created));
  return fill(t.value.notices.ago, { age: formatDuration(lang.value, seconds) });
}

async function load(): Promise<void> {
  try {
    const next = await api.noticesList();
    const added = first ? [] : next.notices.filter((notice) => !previous.has(notice.key));
    first = false;
    previous = new Set(next.notices.map((notice) => notice.key));
    view.value = next;
    loadFailed.value = false;
    if (added.length > 0) announced.value = added.map(noticeTitle).join(" ");
    // The shell marks the cards seen only while the panel is visible; a hidden page is a no-op.
    const seen = await api.noticesSeen();
    view.value = seen;
  } catch {
    loadFailed.value = true;
  }
}

function onVisible(): void {
  if (document.visibilityState === "visible") void load();
}

onMounted(() => {
  void load();
  timer = window.setInterval(load, 2000);
  document.addEventListener("visibilitychange", onVisible);
});

onUnmounted(() => {
  if (timer !== undefined) window.clearInterval(timer);
  document.removeEventListener("visibilitychange", onVisible);
});

async function act(notice: Notice, action: string): Promise<void> {
  if (!action) return;
  busy.value = true;
  error.value = null;
  try {
    view.value = await api.noticesAction(notice.key, action);
    previous = new Set(view.value.notices.map((item) => item.key));
  } catch (e) {
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}

async function clearAll(): Promise<void> {
  busy.value = true;
  error.value = null;
  try {
    view.value = await api.noticesAction("", "clear");
    previous = new Set(view.value.notices.map((item) => item.key));
  } catch (e) {
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <header class="page-head">
    <h1>{{ t.notices.title }}</h1>
    <p class="muted">{{ t.notices.intro }}</p>
  </header>

  <p class="sr-only" aria-live="polite">{{ announced }}</p>

  <p v-if="!view && loadFailed" role="alert" class="warn">{{ t.notices.loadFailed }}</p>
  <p v-else-if="!view" class="muted">{{ t.common.loading }}</p>

  <template v-else>
    <p v-if="error" role="alert" class="warn">{{ error }}</p>
    <p v-if="view.quiet" class="muted small">{{ t.notices.quiet }}</p>
    <div v-if="view.notices.length > 0" class="actions">
      <button :disabled="busy" @click="clearAll">{{ t.notices.clear }}</button>
    </div>
    <p v-if="view.notices.length === 0" class="muted">{{ t.notices.empty }}</p>

    <article v-for="notice in view.notices" :key="notice.key" class="notice" :class="{ quiet: notice.quiet }">
      <h3>{{ noticeTitle(notice) }}</h3>
      <p dir="auto">{{ noticeBody(notice) }}</p>
      <p class="when">{{ when(notice) }}</p>
      <div class="actions">
        <template v-if="notice.kind === 'need' && needAction(notice)">
          <button :disabled="busy" @click="act(notice, needAction(notice))">{{ actionLabel(needAction(notice)) }}</button>
          <button class="link" :disabled="busy" @click="act(notice, 'later')">{{ t.notices.later }}</button>
        </template>
        <template v-else-if="notice.kind === 'proposal'">
          <button :disabled="busy" @click="act(notice, 'run')">{{ t.notices.proposal.run }}</button>
          <button class="link" :disabled="busy" @click="act(notice, 'not_now')">{{ t.notices.proposal.notNow }}</button>
        </template>
        <template v-else-if="notice.kind === 'offer'">
          <button :disabled="busy" @click="act(notice, 'yes')">{{ t.notices.offer.yes }}</button>
          <button :disabled="busy" @click="act(notice, 'always')">{{ t.notices.offer.always }}</button>
          <button class="link" :disabled="busy" @click="act(notice, 'not_now')">{{ t.notices.offer.notNow }}</button>
          <button class="link" :disabled="busy" @click="act(notice, 'never')">{{ t.notices.offer.never }}</button>
        </template>
        <template v-else-if="notice.kind === 'workflow_offer'">
          <button :disabled="busy" @click="act(notice, 'yes')">{{ t.notices.workflowOffer.yes }}</button>
          <button :disabled="busy" @click="act(notice, 'always')">{{ t.notices.workflowOffer.always }}</button>
          <button class="link" :disabled="busy" @click="act(notice, 'not_now')">{{ t.notices.workflowOffer.notNow }}</button>
          <button class="link" :disabled="busy" @click="act(notice, 'never')">{{ t.notices.workflowOffer.never }}</button>
        </template>
        <button
          v-else-if="notice.kind === 'welcome_back' || notice.kind === 'error'"
          class="link"
          :disabled="busy"
          @click="act(notice, 'dismiss')"
        >
          {{ t.notices.dismiss }}
        </button>
      </div>
    </article>
  </template>
</template>
