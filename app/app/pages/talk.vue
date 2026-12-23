<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { api, errorCode, type AiOverview, type ChatLine, type HearOutcome, type SpendingQuoteView, type TaskOutcome } from "~/lib/api";
import { fill, formatPercent } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

type Target = { route: "local" | "remote"; model: string };
type Access = "local" | "time_pass" | "metered";
type Choice = { key: string; label: string; target: Target; access: Access };
type Turn = { from: "person" | "panel"; text: string; heard?: HearOutcome | null; task?: TaskOutcome | null; helperCancelled?: boolean };
type FeedbackAction = "praise" | "treat" | "correct" | "quiet";

const { lang, t } = useI18n();

const overview = ref<AiOverview | null>(null);
const choice = ref("");
const input = ref("");
const messages = ref<Turn[]>([]);
// The answer as it streams; committed to `messages` when the turn ends, so a stop keeps it.
const streaming = ref<string | null>(null);
// The text in the persistent polite region. The region exists from mount, so a screen reader
// hears the deltas (and an answer that arrives with no deltas) instead of a node inserted late.
const announced = ref("");
const running = ref(false);
const failure = ref<string | null>(null);
const toolLines = ref<string[]>([]);
const feedbackNote = ref<string | null>(null);
const helperBusy = ref(false);
// D-068: a paid request past the local pocket-money ceiling waits here for a choice.
const blocked = ref<SpendingQuoteView | null>(null);
const spendingBusy = ref(false);
let requestId: string | null = null;
let announceTimer: number | undefined;

const localModels = computed(() => overview.value?.local.models.filter((m) => !m.remote) ?? []);
const cloudModels = computed(() => overview.value?.gateway.models.filter((m) => m.access === "time_pass") ?? []);
const providerModels = computed(() => overview.value?.gateway.models.filter((m) => m.access === "metered") ?? []);

// Only a ready route is offered, as on the Models page: a blocked one would fail on send.
const choices = computed<Choice[]>(() => {
  const view = overview.value;
  if (!view) return [];
  return [
    ...(view.routes.local.state === "ready"
      ? localModels.value.map((m) => ({
          key: `local:${m.name}`,
          label: `${t.value.models.local} · ${m.name}`,
          target: { route: "local" as const, model: m.name },
          access: "local" as const,
        }))
      : []),
    ...(view.routes.time_pass.state === "ready"
      ? cloudModels.value.map((m) => ({
          key: `remote:${m.id}`,
          label: `${t.value.models.cloud} · ${m.name}`,
          target: { route: "remote" as const, model: m.id },
          access: "time_pass" as const,
        }))
      : []),
    ...(view.routes.metered.state === "ready"
      ? providerModels.value.map((m) => ({
          key: `remote:${m.id}`,
          label: `${t.value.models.providers} · ${m.name}`,
          target: { route: "remote" as const, model: m.id },
          access: "metered" as const,
        }))
      : []),
  ];
});

const chosen = computed(() => choices.value.find((c) => c.key === choice.value) ?? null);

const costLine = computed(() => {
  const c = chosen.value;
  if (!c) return null;
  return c.access === "local" ? t.value.talk.cost.local : c.access === "time_pass" ? t.value.talk.cost.pass : t.value.talk.cost.credit;
});

/** Why no model is offered, in the reader's words; each distinct reason once. */
const routeReasons = computed(() => {
  const view = overview.value;
  if (!view) return [];
  const reasons = new Set<string>();
  for (const availability of Object.values(view.routes)) {
    if (availability.state === "blocked") {
      const words = t.value.routes.blocked[availability.blocker];
      if (words) reasons.add(words);
    }
  }
  return [...reasons];
});

const quickKeys = ["sit", "come", "down", "stand", "praise", "treat", "quiet", "remember", "talk"] as const;
// Feedback trains him on the cue just answered; it stays available while a model streams.
const feedbackActions: FeedbackAction[] = ["praise", "treat", "correct", "quiet"];

onUnmounted(() => {
  if (announceTimer !== undefined) window.clearTimeout(announceTimer);
});

/**
 * The polite region announces the answer as it arrives; once it has had time to be read,
 * the region is emptied so a screen reader returning to it later does not announce the old
 * answer again on every visit.
 */
function scheduleAnnounceClear(): void {
  if (announceTimer !== undefined) window.clearTimeout(announceTimer);
  announceTimer = window.setTimeout(() => {
    announceTimer = undefined;
    if (!running.value) announced.value = "";
  }, 1500);
}

/** Re-reads the model list after a gone model so the stale choice is removed, not retried. */
function refreshOverviewAfterGoneModel(): void {
  api
    .aiOverview()
    .then((view) => {
      overview.value = view;
      if (!choices.value.some((c) => c.key === choice.value)) choice.value = "";
    })
    .catch(() => {});
}

onMounted(() => {
  api
    .aiOverview()
    .then((view) => {
      overview.value = view;
      // Only a free local model is chosen automatically; a paid route stays for the person to
      // pick, so a first question can never spend money without a choice.
      choice.value = choices.value.find((c) => c.access === "local")?.key ?? "";
    })
    .catch(() => {
      failure.value = "internal";
    });
});

/** A quick phrase's label is what it fills, except "remember that …" which needs the open end. */
function quickPhrase(key: (typeof quickKeys)[number]): string {
  const label = t.value.talk.quick[key];
  return key === "remember" ? `${label.replace("…", "").trimEnd()} ` : label;
}

function fillQuick(key: (typeof quickKeys)[number]): void {
  input.value = quickPhrase(key);
}

/**
 * The cue's own words, when the words were a cue. A built-in cue arrives as the trick's
 * internal id, so it is shown by its friendly name; a taught cue is the person's own words
 * and is shown as typed.
 */
function cueOf(heard: HearOutcome | null | undefined): string | null {
  if (!heard || heard.heard.kind !== "cue") return null;
  const detail = heard.heard.detail;
  return t.value.train.tricks[detail] ?? detail;
}

/** The strip's sentence: the core's code, worded in the reader's language. */
function stripWords(heard: HearOutcome | null | undefined): string {
  if (!heard) return "";
  return t.value.talk.heard[heard.message] ?? t.value.talk.heard.unknown ?? "";
}

/** Forgets the memory the strip holds, when it is still there. */
function forget(turn: Turn): void {
  const memory = turn.heard?.memory;
  if (!memory) return;
  api
    .memoryForget(memory.id)
    .then((forgotten) => {
      if (forgotten && turn.heard) turn.heard.memory = null;
    })
    .catch(() => {});
}

function riskName(risk: string): string {
  return (t.value.skills.risks as Record<string, string>)[risk] ?? risk;
}

/** Confirms the helper the interpreter proposed; the host matches the exact stored argv. */
async function approveHelper(turn: Turn): Promise<void> {
  if (!turn.task || turn.task.state !== "helper_waiting" || helperBusy.value) return;
  const task = turn.task;
  helperBusy.value = true;
  failure.value = null;
  try {
    const outcome = await api.helperRun(task.helper, task.arguments, true);
    if (outcome.state === "done") {
      turn.task = { state: "ran", result: outcome.result };
    } else {
      turn.task = null;
      turn.helperCancelled = true;
      failure.value = "no_pending_approval";
    }
  } catch (e) {
    turn.task = null;
    turn.helperCancelled = true;
    failure.value = errorCode(e);
  } finally {
    helperBusy.value = false;
  }
}

async function cancelHelper(turn: Turn): Promise<void> {
  if (!turn.task || turn.task.state !== "helper_waiting") return;
  const task = turn.task;
  try {
    // Withdraw the matching stored approval too; hiding the card alone would leave it live.
    await api.skillApprovalRevoke("run_helper", { helper: task.helper, values: task.arguments });
  } catch (e) {
    failure.value = errorCode(e);
    return;
  }
  turn.task = null;
  turn.helperCancelled = true;
  if (turn.heard) turn.heard = { ...turn.heard, message: "task" };
}

/** The same prompt shape the shell sends to the model, so the ceiling quote and enforcement
 *  measure the same text (the visible transcript plus the new line, capped at 8000). */
function quotePrompt(text: string): string {
  const clean = (value: string) => value.trim();
  const chars = (value: string) => [...value].length;
  const lines = [`person: ${clean(text)}`];
  let used = chars(lines[0]!);
  for (let index = messages.value.length - 1; index >= 0; index -= 1) {
    const message = messages.value[index]!;
    const line = `${message.from === "panel" ? "panel" : "person"}: ${clean(message.text)}`;
    const extra = chars(line) + 1;
    if (used + extra > 8000) break;
    used += extra;
    lines.push(line);
  }
  const joined = lines.reverse().join("\n");
  const whole = [...joined];
  return whole.length > 8000 ? whole.slice(0, 8000).join("") : joined;
}

function send(): void {
  const text = input.value.trim();
  if (!text || running.value) return;
  // The shell decides whether the words need a model at all; a cue, a task or "remember"
  // never consults the ceiling even when a paid model is selected. Only a refusal from the
  // shell is quoted back here to show the pocket-money notice.
  startTalk(text, chosen.value?.target ?? null);
}

function startTalk(text: string, target: Target | null): void {
  // The visible transcript before this line goes with the turn; the page keeps it, not disk.
  const history: ChatLine[] = messages.value.map((m) => ({ from: m.from, text: m.text }));
  const ceilingPrompt = quotePrompt(text);
  blocked.value = null;
  input.value = "";
  messages.value.push({ from: "person", text, heard: null });
  streaming.value = null;
  if (announceTimer !== undefined) {
    window.clearTimeout(announceTimer);
    announceTimer = undefined;
  }
  announced.value = "";
  toolLines.value = [];
  feedbackNote.value = null;
  failure.value = null;
  running.value = true;
  // Fixed before the first attempt, so a Stop can name the same request the shell runs.
  requestId = `talk-${Date.now()}-${Math.random().toString(36).slice(2)}`;
  api
    .talk(text, history, target, requestId, (event) => {
      switch (event.type) {
        case "delta":
          streaming.value = (streaming.value ?? "") + event.text;
          announced.value = streaming.value;
          break;
        case "tool_used":
          toolLines.value.push(event.name.startsWith("mcp_") ? t.value.models.toolUsedApp : t.value.models.toolUsed);
          break;
        case "failed":
          failure.value = event.code;
          if (event.code === "model_gone") refreshOverviewAfterGoneModel();
          break;
        default:
          break;
      }
    })
    .then((outcome) => {
      const turn = messages.value[messages.value.length - 1];
      if (turn && turn.from === "person") {
        turn.heard = outcome.heard;
        turn.task = outcome.task;
      }
      const answer = outcome.answer ?? streaming.value;
      if (answer !== null && answer.trim() !== "") {
        messages.value.push({ from: "panel", text: answer });
      }
      // A turn that answered with no deltas never touched `streaming`; writing the answer
      // into the persistent region is what announces it. A streamed one is already there.
      if (streaming.value === null && answer && answer.trim() !== "") announced.value = answer;
      if (announced.value !== "") scheduleAnnounceClear();
      streaming.value = null;
      running.value = false;
      requestId = null;
    })
    .catch((e) => {
      const code = errorCode(e);
      streaming.value = null;
      announced.value = "";
      running.value = false;
      requestId = null;
      if (code === "spending_ceiling" && target?.route === "remote") {
        // The shell refused the request before any model call: restore the line and offer
        // the same choice the preflight quote would have shown.
        if (messages.value[messages.value.length - 1]?.from === "person" && messages.value[messages.value.length - 1]?.text === text) {
          messages.value.pop();
        }
        if (!input.value.trim()) input.value = text;
        api
          .spendingQuote(target.route, target.model, ceilingPrompt)
          .then((quote) => {
            if (!quote.allowed) blocked.value = quote;
            else failure.value = code;
          })
          .catch(() => {
            failure.value = code;
          });
        return;
      }
      failure.value = code;
    });
}

const localChoice = computed(() => choices.value.find((c) => c.access === "local") ?? null);

/** The blocked request goes to the free local model instead, sent at once. */
function useLocalForBlocked(): void {
  const local = localChoice.value;
  const text = input.value.trim();
  if (!local || !text) return;
  choice.value = local.key;
  blocked.value = null;
  startTalk(text, local.target);
}

/** One tap raises the ceiling to the next whole unit above what the request needs, then sends it. */
function raiseForBlocked(): void {
  const quote = blocked.value;
  if (!quote || quote.raise_to_micro === null || spendingBusy.value) return;
  spendingBusy.value = true;
  api
    .spendingSetCeiling((quote.raise_to_micro / 1_000_000).toFixed(2), quote.period)
    .then(() => {
      blocked.value = null;
      spendingBusy.value = false;
      void send();
    })
    .catch((e) => {
      spendingBusy.value = false;
      failure.value = errorCode(e);
    });
}

function stop(): void {
  if (requestId) api.aiCancel(requestId).catch(() => {});
}

/** Praise, treat, correct or hush what he just did; the core trains within its window. */
function giveFeedback(kind: FeedbackAction): void {
  api
    .trainingFeedback(kind)
    .then((outcome) => {
      feedbackNote.value = t.value.talk.heard[outcome.message] ?? null;
    })
    .catch(() => {});
}

const failureMessage = computed(() => {
  const code = failure.value;
  if (!code) return null;
  return t.value.errors[code] ?? t.value.errors.internal;
});
</script>

<template>
  <header class="page-head">
    <h1>{{ t.talk.title }}</h1>
    <p class="muted">{{ t.talk.intro }}</p>
  </header>

  <section class="card">
    <select v-model="choice" :aria-label="t.talk.pick">
      <option value="">{{ t.talk.noModel }}</option>
      <option v-for="c in choices" :key="c.key" :value="c.key">{{ c.label }}</option>
    </select>
    <p v-if="costLine" class="muted small">{{ costLine }}</p>
    <p v-if="choices.length === 0" class="muted no-route">{{ t.talk.noRoute }}</p>
    <ul v-if="choices.length === 0 && routeReasons.length" class="blocked small muted">
      <li v-for="reason in routeReasons" :key="reason">{{ reason }}</li>
    </ul>
  </section>

  <SpendingNotice
    v-if="blocked"
    :quote="blocked"
    :local-available="!!localChoice"
    :busy="spendingBusy"
    @local="useLocalForBlocked"
    @raise="raiseForBlocked"
    @cancel="blocked = null"
  />

  <section class="card talk-conversation">
    <!-- Persistent from mount, so the stream (and a no-delta answer) is announced; a live
         region inserted with its text is not. Each delta is announced, not the whole answer. -->
    <p class="sr-only" aria-live="polite" aria-atomic="false">{{ announced }}</p>
    <p v-if="messages.length === 0 && streaming === null" class="muted">{{ t.talk.empty }}</p>
    <div v-for="(message, index) in messages" :key="index" class="message" :class="message.from">
      <span class="label muted small">{{ message.from === "person" ? t.talk.youLabel : t.talk.answerLabel }}</span>
      <p class="answer" dir="auto">{{ message.text }}</p>
      <p v-if="message.heard" class="strip muted small" dir="auto">
        <template v-if="cueOf(message.heard)">“{{ cueOf(message.heard) }}” — </template>
        {{ stripWords(message.heard) }}
        <template v-if="message.heard.strength !== null">
          · {{ fill(t.talk.strength, { percent: formatPercent(lang, message.heard.strength) }) }}
        </template>
        <template v-if="message.heard.memory">
          “{{ message.heard.memory.text }}”
          <button type="button" class="link" @click="forget(message)">{{ t.talk.forget }}</button>
        </template>
      </p>
      <template v-if="message.task">
        <pre v-if="message.task.state === 'ran' && message.task.result.detail" class="detail" dir="auto">{{ message.task.result.detail }}</pre>
        <p v-if="message.task.state === 'waiting'" class="muted small">
          <NuxtLink to="/notices">{{ t.talk.waitingLink }}</NuxtLink>
        </p>
        <div v-if="message.task.state === 'helper_waiting'" class="confirm">
          <p class="small"><strong>{{ t.talk.helper.confirm }}</strong></p>
          <pre class="detail" dir="auto">{{ message.task.preview.argv.join(" ") }}</pre>
          <p class="small muted" dir="auto">{{ fill(t.talk.helper.cwd, { path: message.task.preview.cwd }) }}</p>
          <p class="small muted">
            {{ fill(t.talk.helper.risk, { risk: riskName(message.task.preview.risk) }) }}
            <template v-if="message.task.preview.sandbox"> · {{ t.talk.helper.sandbox }}</template>
          </p>
          <div class="actions">
            <button type="button" :disabled="helperBusy" @click="approveHelper(message)">{{ t.talk.helper.run }}</button>
            <button type="button" class="link" :disabled="helperBusy" @click="cancelHelper(message)">{{ t.talk.helper.cancel }}</button>
          </div>
        </div>
      </template>
      <p v-if="message.helperCancelled" class="muted small">{{ t.talk.helper.cancelled }}</p>
    </div>
    <!-- Sighted users read the growing answer; the polite region above is the accessible copy. -->
    <div v-if="streaming !== null" class="message panel live" aria-hidden="true">
      <span class="label muted small">{{ t.talk.answerLabel }}</span>
      <p class="answer" dir="auto">{{ streaming }}</p>
    </div>
    <p v-for="(line, index) in toolLines" :key="`tool-${index}`" class="muted small tool-used">{{ line }}</p>
    <p v-if="failureMessage" role="alert" class="warn">{{ failureMessage }}</p>
  </section>

  <section class="card">
    <label class="field wide">
      <span>{{ t.talk.inputLabel }}</span>
      <textarea v-model="input" :rows="3" :placeholder="t.talk.inputPlaceholder" dir="auto" @keydown.enter.exact.prevent="send" />
    </label>
    <div class="actions">
      <button :disabled="running || !input.trim()" @click="send">{{ t.common.send }}</button>
      <button :disabled="!running" @click="stop">{{ t.common.cancel }}</button>
    </div>
    <div class="quick">
      <button v-for="key in quickKeys" :key="key" type="button" class="link" @click="fillQuick(key)">
        {{ t.talk.quick[key] }}
      </button>
    </div>
    <div class="feedback">
      <button v-for="kind in feedbackActions" :key="kind" type="button" class="link" @click="giveFeedback(kind)">
        {{ t.talk.feedback[kind] }}
      </button>
    </div>
    <p v-if="feedbackNote" class="muted small feedback-note">{{ feedbackNote }}</p>
  </section>
</template>
