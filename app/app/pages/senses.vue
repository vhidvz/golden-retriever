<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import {
  api,
  errorCode,
  type CoarseStep,
  type ContextNoteView,
  type DesktopAction,
  type SenseModelChoice,
  type SenseSource,
  type RewindResultView,
  type SensesView,
} from "~/lib/api";
import { fill, isolate, formatNumber, formatPercent } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

const { lang, t } = useI18n();

const view = ref<SensesView | null>(null);
const loadFailed = ref(false);
const error = ref<string | null>(null);
const busy = ref(false);
const focusHelperStatus = ref<string | null>(null);
const focusHelperError = ref<string | null>(null);
const request = ref("");
const looking = ref<"screen" | "camera" | null>(null);
const look = ref<{ kind: "screen" | "camera"; summary: string } | null>(null);
const lookError = ref<string | null>(null);
// The last rewind's outcome, shown once below the desktop control card (D-069).
const rewindResult = ref<RewindResultView | null>(null);
let pollTimer: number | undefined;
let lastEscape = 0;

const sources: SenseSource[] = ["system", "desktop", "window_titles", "screen", "camera", "microphone", "accessibility", "context", "glances"];
const signalSources = [
  "pointer_click",
  "accessibility_activation",
  "shortcuts",
  "menu",
  "file_ops",
  "notifications",
  "overview",
] as const;
const activeStates = ["thinking", "awaiting_approval", "executing"] as const;

const working = computed(() => !!view.value && (activeStates as readonly string[]).includes(view.value.state));
const listening = computed(() => view.value?.state === "listening");
const canRun = computed(
  () => !!view.value && view.value.desktop_control && !view.value.privacy && !working.value && request.value.trim().length > 0,
);
const pending = computed(() => view.value?.pending ?? null);
const visionKey = computed(() => (view.value ? `${view.value.vision_route}:${view.value.vision_model}` : ""));
const audioKey = computed(() => (view.value ? `local:${view.value.audio_model}` : ""));

const visionOptions = computed<SenseModelChoice[]>(() => {
  const current = view.value;
  if (!current) return [];
  const list = [...current.vision_models];
  const route = current.vision_route === "remote" ? "remote" : "local";
  if (!list.some((choice) => choice.route === route && choice.model === current.vision_model)) {
    list.unshift({ route, model: current.vision_model });
  }
  return list;
});
const audioOptions = computed<SenseModelChoice[]>(() => {
  const current = view.value;
  if (!current) return [];
  const list = [...current.audio_models];
  if (!list.some((choice) => choice.model === current.audio_model)) {
    list.unshift({ route: "local", model: current.audio_model });
  }
  return list;
});

const systemOff = computed(() => !view.value || view.value.privacy || !view.value.senses.system);
const systemIdle = computed(() => {
  if (!view.value) return "";
  if (systemOff.value) return t.value.senses.systemReading.off;
  const seconds = view.value.system.idle_secs;
  return seconds === null ? t.value.common.unknown : fill(t.value.senses.systemReading.idle, { n: formatNumber(lang.value, seconds) });
});
const systemLock = computed(() => {
  if (!view.value) return "";
  if (systemOff.value) return t.value.senses.systemReading.off;
  const locked = view.value.system.locked;
  return locked === null ? t.value.common.unknown : locked ? t.value.senses.systemReading.locked : t.value.senses.systemReading.unlocked;
});
const systemLoad = computed(() => {
  if (!view.value) return "";
  if (systemOff.value) return t.value.senses.systemReading.off;
  const percent = view.value.system.load_percent;
  return percent === null ? t.value.common.unknown : fill(t.value.senses.systemReading.load, { percent: formatPercent(lang.value, percent / 100) });
});

function errorText(code: string): string {
  return t.value.senses.errors[code] ?? t.value.errors[code] ?? t.value.errors.internal ?? code;
}

/** The memory-only typing note in words: app, kind and counts, never the text. */
function contextLine(note: ContextNoteView): string {
  const kind = t.value.senses.accessibilityContext.kinds[note.kind] ?? note.kind;
  return fill(t.value.senses.accessibilityContext.contextLine, {
    app: isolate(note.app),
    kind: isolate(kind),
    words: formatNumber(lang.value, note.words),
    chars: formatNumber(lang.value, note.chars),
    age: note.age_secs < 60
      ? fill(t.value.common.secondsAgo, { n: formatNumber(lang.value, note.age_secs) })
      : fill(t.value.common.minutesAgo, { n: formatNumber(lang.value, Math.floor(note.age_secs / 60)) }),
  });
}

/** One coarse signal step in plain words: summaries only, never a name hash or raw text. */
function stepText(step: CoarseStep): string {
  const words = t.value.senses.signals;
  switch (step.step) {
    case "opened_app":
      return fill(words.steps.opened_app ?? "", { app: isolate(step.app) });
    case "click": {
      const key = step.button === 1 ? "left" : step.button === 2 ? "middle" : step.button === 3 ? "right" : String(step.button);
      const button = words.buttons[key] ?? key;
      return fill(words.steps.click ?? "", { button, region: isolate(step.region) });
    }
    case "shortcut":
      return fill(words.steps.shortcut ?? "", { class: isolate(step.class) });
    case "menu_item":
      return fill(words.steps.menu_item ?? "", { app: isolate(step.app) });
    case "file_op":
      return fill(words.steps.file_op ?? "", { app: isolate(step.app), kind: words.fileKinds[step.kind] ?? step.kind });
    case "notification":
      return fill(words.steps.notification ?? "", { app: isolate(step.app) });
    case "overview":
      return step.open ? (words.steps.overview_open ?? "") : (words.steps.overview_closed ?? "");
    case "accessibility_activation":
      return fill(words.steps.accessibility_activation ?? "", { role: isolate(step.role), app: isolate(step.app) });
  }
}

function shapeSummary(steps: CoarseStep[]): string {
  return steps.map(stepText).join(" → ");
}

/** How the person answered one learned signal shape, in one plain sentence. */
function shapeAnswer(shape: { standing_yes: boolean; never: boolean; accepted: number; declined: number }): string {
  const words = t.value.senses.signals;
  if (shape.standing_yes) return words.answerStandingYes;
  if (shape.never) return words.answerNever;
  if (shape.accepted > 0 || shape.declined > 0) {
    return fill(words.answerCounts, {
      yes: formatNumber(lang.value, shape.accepted),
      no: formatNumber(lang.value, shape.declined),
    });
  }
  return words.answerNone;
}

function revokeSignal(key: string): void {
  void apply(api.sensesSignalRevoke(key));
}

function modelLabel(choice: SenseModelChoice): string {
  const kind = t.value.senses.models[choice.route === "local" ? "local" : "cloud"];
  return `${kind} · ${choice.model}`;
}

function stateLabel(): string {
  return view.value ? (t.value.senses.states[view.value.state] ?? view.value.state) : "";
}

function actionKindLabel(kind: string): string {
  return t.value.senses.actionKinds[kind] ?? kind;
}

/** A plan action in the person's words; the approval card must show what will happen. */
function describeAction(action: DesktopAction): string {
  const kind = action.action;
  const text = (key: string) => (action[key] == null ? "" : String(action[key]));
  const values: Record<string, string | number> = {};
  for (const key of ["x", "y", "from_x", "from_y", "to_x", "to_y", "dx", "dy"]) {
    values[key] = formatNumber(lang.value, Number(action[key] ?? 0));
  }
  if (kind === "hotkey") {
    values.keys = Array.isArray(action.keys) ? (action.keys as unknown[]).map(String).join(" + ") : "";
  }
  if (kind === "key") values.key = text("key");
  if (kind === "type") values.text = text("text");
  if (kind === "wait") values.ms = formatNumber(lang.value, Number(action.ms ?? 0));
  if (kind === "ask") values.question = text("question");
  if (kind === "click") {
    const button = text("button") || "left";
    values.button = t.value.senses.buttons[button] ?? button;
    if (Number(action.count ?? 1) === 2) {
      return fill(t.value.senses.actions.double_click ?? "", values);
    }
  }
  const template = t.value.senses.actions[kind] ?? t.value.senses.actions.unknown ?? "";
  return fill(template, values);
}

const presenceText = computed(() => {
  const current = view.value;
  if (!current || current.privacy || !current.senses.camera) return "";
  if (!current.capabilities.camera) return t.value.senses.presence.unavailable;
  if (current.presence === null) return t.value.senses.presence.waiting;
  return current.presence ? t.value.senses.presence.here : t.value.senses.presence.absent;
});

function lookDisabled(kind: "screen" | "camera"): boolean {
  const current = view.value;
  if (!current || current.privacy || busy.value || looking.value !== null) return true;
  if (kind === "screen") return !current.senses.screen || !current.capabilities.screen;
  return !current.senses.camera || !current.capabilities.camera;
}

async function load(): Promise<void> {
  try {
    const next = await api.sensesState();
    view.value = next;
    if ((activeStates as readonly string[]).includes(next.state)) rewindResult.value = null;
    loadFailed.value = false;
  } catch {
    if (!view.value) loadFailed.value = true;
  }
}

/** Rewinds the last desktop task once: fields, previous window and any skill change. */
async function rewind(): Promise<void> {
  if (busy.value || !view.value?.rewind?.available) return;
  busy.value = true;
  error.value = null;
  try {
    rewindResult.value = await api.desktopRewind();
    await load();
  } catch (e) {
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}

function rewindLines(result: RewindResultView): string[] {
  const lines: string[] = [];
  if (result.restored_fields > 0) {
    const forms = t.value.senses.rewind.fields;
    const count = formatNumber(lang.value, result.restored_fields);
    lines.push(fill(result.restored_fields === 1 ? forms.one : forms.other, { count }));
  }
  if (result.restored_window) lines.push(t.value.senses.rewind.windowBack);
  if (result.undone_skill) lines.push(t.value.senses.rewind.skillUndone);
  if (lines.length === 0) lines.push(t.value.senses.rewind.nothing);
  for (const code of result.limits) lines.push(t.value.senses.rewind.limits[code] ?? code);
  return lines;
}

function schedulePoll(): void {
  pollTimer = window.setTimeout(async () => {
    if (view.value && (working.value || listening.value || view.value.audio_active)) {
      await load();
    } else {
      // Keep the hardware/model state fresh at a quiet cadence.
      await load();
    }
    if (pollTimer !== undefined) schedulePoll();
  }, 800);
}

async function apply(work: Promise<SensesView>): Promise<void> {
  busy.value = true;
  error.value = null;
  try {
    view.value = await work;
  } catch (e) {
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}

function toggleSense(source: SenseSource): void {
  if (!view.value) return;
  void apply(api.sensesSet(source, !view.value.senses[source]));
}

function setVision(event: Event): void {
  const value = (event.target as HTMLSelectElement).value;
  const separator = value.indexOf(":");
  const route = value.slice(0, separator) === "remote" ? "remote" : "local";
  const model = value.slice(separator + 1);
  void apply(api.sensesSetModel("vision", { route, model }));
}

function setAudio(event: Event): void {
  const value = (event.target as HTMLSelectElement).value;
  void apply(api.sensesSetModel("audio", { route: "local", model: value }));
}

function setControl(event: Event): void {
  void apply(api.sensesSetControl((event.target as HTMLInputElement).checked));
}

function setCameraVision(event: Event): void {
  void apply(api.sensesSetCameraVision((event.target as HTMLInputElement).checked));
}

function toggleListen(): void {
  if (!view.value) return;
  void apply(api.desktopVoice(!view.value.desktop_listen));
}

/** Opens or cancels the one-utterance pet-to-talk window (D-064). */
function togglePetTalk(): void {
  if (!view.value) return;
  void apply(api.petTalkToggle());
}

async function lookAt(kind: "screen" | "camera"): Promise<void> {
  looking.value = kind;
  lookError.value = null;
  try {
    const result = kind === "screen" ? await api.sensesLookScreen() : await api.sensesLookCamera();
    look.value = { kind, summary: result.summary };
  } catch (e) {
    lookError.value = errorText(errorCode(e));
  } finally {
    looking.value = null;
  }
}

async function runCommand(): Promise<void> {
  if (!canRun.value || !view.value) return;
  const text = request.value.trim();
  busy.value = true;
  error.value = null;
  rewindResult.value = null;
  try {
    view.value = await api.desktopCommand(text);
    request.value = "";
  } catch (e) {
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}

function approve(): void {
  void apply(api.desktopApprove());
}

function cancel(): void {
  void apply(api.desktopCancel());
}

function stop(): void {
  void apply(api.desktopStop());
}

async function privacyOff(): Promise<void> {
  try {
    await api.lifeAction("privacy_off");
  } catch {
    // The panel still shows privacy on; a later refresh sees the shell's state.
  }
  await load();
}

function clearObservations(): void {
  void apply(api.sensesClearObservations());
}

async function installFocusHelper(kind: "gnome" | "kde"): Promise<void> {
  focusHelperError.value = null;
  try {
    focusHelperStatus.value = await api.sensesFocusHelperInstall(kind);
  } catch (error) {
    focusHelperError.value = errorText(errorCode(error));
  }
}

function onKey(event: KeyboardEvent): void {
  if (event.key !== "Escape" || !view.value) return;
  // Esc cancels an open pet-to-talk window (D-064); the desktop agent keeps its double Esc.
  if (view.value.pet_talk) {
    void apply(api.petTalkToggle());
    return;
  }
  const now = Date.now();
  if (now - lastEscape < 700 && (working.value || listening.value)) {
    lastEscape = 0;
    stop();
    return;
  }
  lastEscape = now;
}

onMounted(() => {
  void load();
  schedulePoll();
  window.addEventListener("keydown", onKey);
});

onUnmounted(() => {
  if (pollTimer !== undefined) {
    window.clearTimeout(pollTimer);
    pollTimer = undefined;
  }
  window.removeEventListener("keydown", onKey);
});
</script>

<template>
  <header class="page-head">
    <h1>{{ t.senses.title }}</h1>
    <p class="muted">{{ t.senses.intro }}</p>
  </header>

  <p v-if="!view && loadFailed" role="alert" class="warn">{{ t.senses.loadFailed }}</p>
  <p v-else-if="!view" class="muted">{{ t.common.loading }}</p>

  <template v-else>
    <section v-if="view.privacy" class="card">
      <p role="alert" class="warn">{{ t.senses.privacy }}</p>
      <button :disabled="busy" @click="privacyOff">{{ t.senses.privacyOff }}</button>
    </section>

    <p v-if="error" role="alert" class="warn">{{ error }}</p>

    <section class="card">
      <h2>{{ t.senses.title }}</h2>
      <div class="actions">
        <button :disabled="busy" @click="load()">{{ t.senses.refresh }}</button>
        <button :disabled="busy" @click="installFocusHelper('gnome')">{{ t.senses.focusHelperGnome }}</button>
        <button :disabled="busy" @click="installFocusHelper('kde')">{{ t.senses.focusHelperKde }}</button>
      </div>
      <p class="muted small">{{ t.senses.focusHelperHint }}</p>
      <p v-if="focusHelperStatus" class="ok small">{{ t.senses.focusHelperStates[focusHelperStatus] ?? focusHelperStatus }}</p>
      <p v-if="focusHelperError" role="alert" class="warn small">{{ focusHelperError }}</p>
      <ul class="known">
        <li v-for="source in sources" :key="source">
          <div class="grow">
            <strong>{{ t.senses.senses[source] }}</strong>
            <p class="muted small">{{ t.senses.senseHints[source] }}</p>
          </div>
          <label class="field-row">
            <input
              type="checkbox"
              :checked="view.senses[source]"
              :disabled="busy || view.privacy"
              :aria-label="t.senses.senses[source]"
              @change="toggleSense(source)"
            />
          </label>
        </li>
      </ul>
    </section>

    <section class="card">
      <h2>{{ t.senses.availability.title }}</h2>
      <dl class="facts">
        <dt>{{ t.senses.availability.screen }}</dt>
        <dd>{{ view.capabilities.screen ? t.senses.availability.available : t.senses.availability.unavailable }}</dd>
        <dt>{{ t.senses.availability.camera }}</dt>
        <dd>{{ view.capabilities.camera ? t.senses.availability.available : t.senses.availability.unavailable }}</dd>
        <dt>{{ t.senses.availability.microphone }}</dt>
        <dd>{{ view.capabilities.microphone ? t.senses.availability.available : t.senses.availability.unavailable }}</dd>
        <dt>{{ t.senses.availability.accessibility }}</dt>
        <dd>{{ view.capabilities.accessibility ? t.senses.availability.available : t.senses.availability.unavailable }}</dd>
      </dl>
      <p v-if="view.audio_active" class="small muted">
        {{ t.senses.control.audioLevel }}: {{ formatPercent(lang, view.audio_level) }}
      </p>
      <p v-if="view.audio_error" role="alert" class="warn">{{ errorText(view.audio_error) }}</p>
    </section>

    <section class="card">
      <h2>{{ t.senses.systemReading.title }}</h2>
      <dl class="facts">
        <dt>{{ t.senses.systemReading.idleLabel }}</dt>
        <dd>{{ systemIdle }}</dd>
        <dt>{{ t.senses.systemReading.lockLabel }}</dt>
        <dd>{{ systemLock }}</dd>
        <dt>{{ t.senses.systemReading.loadLabel }}</dt>
        <dd>{{ systemLoad }}</dd>
      </dl>
    </section>

    <section class="card">
      <h2>{{ t.senses.accessibilityContext.title }}</h2>
      <p class="muted small">{{ t.senses.accessibilityContext.note }}</p>
      <h3>{{ t.senses.accessibilityContext.focusedTitle }}</h3>
      <p v-if="!view.senses.accessibility || !view.senses.desktop || view.privacy" class="muted">{{ t.senses.accessibilityContext.focusedOff }}</p>
      <p v-else-if="view.focused_control">
        <bdi>{{ view.focused_control.app }}</bdi> · <bdi>{{ view.focused_control.role }}</bdi> · <bdi>{{ view.focused_control.name }}</bdi>
      </p>
      <p v-else class="muted">{{ t.senses.accessibilityContext.focusedNone }}</p>
      <h3>{{ t.senses.accessibilityContext.contextTitle }}</h3>
      <p v-if="!view.senses.context || !view.senses.desktop || view.privacy" class="muted">{{ t.senses.accessibilityContext.contextOff }}</p>
      <p v-else-if="view.context_note">{{ contextLine(view.context_note) }}</p>
      <p v-else class="muted">{{ t.senses.accessibilityContext.contextNone }}</p>
      <button :disabled="busy" @click="clearObservations">{{ t.senses.accessibilityContext.clear }}</button>
    </section>

    <section class="card signals">
      <h2>{{ t.senses.signals.title }}</h2>
      <p class="muted small">{{ t.senses.signals.intro }}</p>
      <p class="small muted">{{ view.signals.desktop_on ? t.senses.signals.listeningOn : t.senses.signals.listeningOff }}</p>
      <p class="small muted">{{ view.signals.accessibility_on ? t.senses.signals.accessibilityOn : t.senses.signals.accessibilityOff }}</p>
      <h3>{{ t.senses.signals.availabilityTitle }}</h3>
      <dl class="facts">
        <template v-for="source in signalSources" :key="source">
          <dt>{{ t.senses.signals.sources[source] }}</dt>
          <dd>
            {{
              view.signals.availability[source]
                ? t.senses.signals.available
                : t.senses.signals.unavailable
            }}
          </dd>
        </template>
      </dl>
      <h3>{{ t.senses.signals.learnedTitle }}</h3>
      <p v-if="view.signals.learned.length === 0" class="muted">{{ t.senses.signals.learnedEmpty }}</p>
      <ul v-else class="known">
        <li v-for="shape in view.signals.learned" :key="shape.key">
          <span class="grow">
            <span class="cue" dir="auto">{{ shapeSummary(shape.steps) }}</span>
            <span class="muted small">
              {{
                fill(t.senses.signals.seen, {
                  times: formatNumber(lang, shape.times),
                  days: formatNumber(lang, shape.days),
                })
              }}
            </span>
            <span class="muted small">{{ shape.auto_run ? t.senses.signals.autoRun : t.senses.signals.alwaysAsks }}</span>
            <span class="muted small">{{ shapeAnswer(shape) }}</span>
          </span>
          <button
            v-if="shape.standing_yes || shape.never"
            type="button"
            class="link"
            :disabled="busy"
            :aria-label="`${t.senses.signals.revoke}: ${shapeSummary(shape.steps)}`"
            @click="revokeSignal(shape.key)"
          >
            {{ t.senses.signals.revoke }}
          </button>
        </li>
      </ul>
      <h3>{{ t.senses.signals.answersTitle }}</h3>
      <p v-if="view.signals.answers.length === 0" class="muted">{{ t.senses.signals.answersEmpty }}</p>
      <ul v-else class="known">
        <li v-for="answer in view.signals.answers" :key="`answer-${answer.key}`">
          <span class="grow" dir="auto">{{ shapeSummary(answer.steps) }}</span>
          <span class="muted small">
            {{ answer.standing_yes ? t.senses.signals.answerStandingYes : t.senses.signals.answerNever }} ·
            {{ answer.auto_run ? t.senses.signals.autoRun : t.senses.signals.alwaysAsks }}
          </span>
          <button
            type="button"
            class="link"
            :disabled="busy"
            :aria-label="`${t.senses.signals.revoke}: ${shapeSummary(answer.steps)}`"
            @click="revokeSignal(answer.key)"
          >
            {{ t.senses.signals.revoke }}
          </button>
        </li>
      </ul>
    </section>

    <section class="card">
      <h2>{{ t.senses.glances.title }}</h2>
      <p class="muted small">{{ t.senses.glances.intro }}</p>
      <p v-if="view.last_glance" dir="auto">{{ view.last_glance }}</p>
      <p v-else class="muted">{{ t.senses.glances.none }}</p>
      <button :disabled="busy" @click="clearObservations">{{ t.senses.glances.clear }}</button>
    </section>

    <section class="card">
      <h2>{{ t.senses.models.title }}</h2>
      <p v-if="visionOptions.length === 0 && audioOptions.length === 0" class="muted">{{ t.senses.models.none }}</p>
      <label class="arg-field">
        <span>{{ t.senses.models.vision }}</span>
        <select :value="visionKey" :disabled="busy" :aria-label="t.senses.models.vision" @change="setVision">
          <option v-for="choice in visionOptions" :key="`${choice.route}:${choice.model}`" :value="`${choice.route}:${choice.model}`">
            {{ modelLabel(choice) }}
          </option>
        </select>
      </label>
      <label class="arg-field">
        <span>{{ t.senses.models.audio }}</span>
        <select :value="audioKey" :disabled="busy" :aria-label="t.senses.models.audio" @change="setAudio">
          <option v-for="choice in audioOptions" :key="`${choice.route}:${choice.model}`" :value="`${choice.route}:${choice.model}`">
            {{ modelLabel(choice) }}
          </option>
        </select>
      </label>
    </section>

    <section class="card">
      <h2>{{ t.senses.looks.title }}</h2>
      <p v-if="looking" class="muted">{{ t.senses.looks.looking }}</p>
      <div class="actions">
        <button :disabled="lookDisabled('screen')" @click="lookAt('screen')">{{ t.senses.looks.screen }}</button>
        <button :disabled="lookDisabled('camera')" @click="lookAt('camera')">{{ t.senses.looks.camera }}</button>
      </div>
      <p v-if="!view.senses.screen" class="small muted">{{ t.senses.looks.screenOff }}</p>
      <p v-if="!view.senses.camera" class="small muted">{{ t.senses.looks.cameraOff }}</p>
      <p v-else-if="presenceText" class="small muted" role="status">
        {{ t.senses.presence.title }}: {{ presenceText }}
      </p>
      <p v-if="lookError" role="alert" class="warn">{{ lookError }}</p>
      <div v-if="look" class="detail" dir="auto">
        <p class="small muted">{{ look.kind === "screen" ? t.senses.looks.screenSummary : t.senses.looks.cameraSummary }}</p>
        <p>{{ look.summary }}</p>
      </div>
    </section>

    <section class="card">
      <h2>{{ t.senses.control.title }}</h2>
      <p class="muted">{{ t.senses.control.description }}</p>
      <label class="field-row">
        <input type="checkbox" :checked="view.desktop_control" :disabled="busy || view.privacy" @change="setControl" />
        <span>{{ t.senses.control.enable }}</span>
      </label>
      <label class="field-row">
        <input type="checkbox" :checked="view.camera_vision" :disabled="busy || view.privacy || !view.senses.camera" @change="setCameraVision" />
        <span>{{ t.senses.control.cameraVision }}</span>
      </label>
      <div class="actions">
        <button :disabled="busy || view.privacy || !view.desktop_control || !view.senses.microphone" @click="toggleListen">
          {{ view.desktop_listen ? t.senses.control.stopVoice : t.senses.control.startVoice }}
        </button>
        <button v-if="working || listening" class="link" :disabled="busy" @click="stop">{{ t.senses.control.stop }}</button>
      </div>
      <p class="small muted" aria-live="polite">
        {{ stateLabel() }}
        <span v-if="view.last_rounds > 0"> · {{ fill(t.senses.control.rounds, { n: formatNumber(lang, view.last_rounds) }) }}</span>
      </p>
      <p v-if="view.last_error" role="alert" class="warn">{{ errorText(view.last_error) }}</p>

      <form @submit.prevent="runCommand">
        <label class="arg-field">
          <span>{{ t.senses.control.requestLabel }}</span>
          <input
            v-model="request"
            dir="auto"
            :placeholder="t.senses.control.requestPlaceholder"
            :disabled="busy || working || view.privacy || !view.desktop_control"
          />
        </label>
        <button type="submit" :disabled="busy || !canRun">{{ t.senses.control.run }}</button>
      </form>
      <p v-if="working && !pending" class="muted">{{ t.senses.control.noPlan }}</p>

      <div v-if="pending" class="confirm">
        <h3>{{ t.senses.control.planTitle }}</h3>
        <p>{{ t.senses.control.waiting }}</p>
        <p class="small muted">
          {{ fill(t.senses.control.round, { n: formatNumber(lang, pending.round) }) }} ·
          {{ t.senses.control.requestLabel }}: <span dir="auto">{{ pending.request }}</span>
        </p>
        <p v-if="pending.say" dir="auto">{{ t.senses.control.sayLabel }}: {{ pending.say }}</p>
        <p class="small">
          {{ t.senses.control.confidence }}: {{ t.senses.control.confidenceWords[pending.confidence] ?? pending.confidence }}
        </p>
        <p v-if="pending.risky" role="alert" class="warn">{{ t.senses.control.risky }}</p>
        <ul class="known">
          <li v-for="(action, index) in pending.actions" :key="index">
            <span class="grow" dir="auto">{{ describeAction(action) }}</span>
          </li>
        </ul>
        <div class="actions">
          <button :disabled="busy" @click="approve">{{ t.senses.control.approve }}</button>
          <button class="link" :disabled="busy" @click="cancel">{{ t.senses.control.cancel }}</button>
        </div>
      </div>

      <div v-if="view.last_heard || view.last_say || view.last_actions.length > 0" class="detail">
        <p v-if="view.last_heard" dir="auto"><strong>{{ t.senses.control.lastHeard }}:</strong> {{ view.last_heard }}</p>
        <p v-if="view.last_say" dir="auto"><strong>{{ t.senses.control.lastSay }}:</strong> {{ view.last_say }}</p>
        <div v-if="view.last_actions.length > 0">
          <strong>{{ t.senses.control.lastActions }}:</strong>
          <ul>
            <li v-for="(kind, index) in view.last_actions" :key="index">{{ actionKindLabel(kind) }}</li>
          </ul>
        </div>
      </div>
      <div v-if="view.rewind" class="detail rewind">
        <strong>{{ t.senses.rewind.title }}</strong>
        <p class="small muted">{{ t.senses.rewind.hint }}</p>
        <ul v-if="view.rewind.limits.length" class="small muted">
          <li v-for="code in view.rewind.limits" :key="code">{{ t.senses.rewind.limits[code] ?? code }}</li>
        </ul>
        <div v-if="view.rewind.available" class="actions">
          <button type="button" :disabled="busy || !view.desktop_control || view.privacy" @click="rewind">
            {{ t.senses.rewind.action }}
          </button>
        </div>
      </div>
      <div v-if="rewindResult" class="detail rewind-result">
        <ul>
          <li v-for="line in rewindLines(rewindResult)" :key="line">{{ line }}</li>
        </ul>
      </div>
    </section>

    <section class="card pet-talk">
      <h2>{{ t.senses.petTalk.title }}</h2>
      <p class="muted small">{{ t.senses.petTalk.hint }}</p>
      <div class="actions">
        <button
          type="button"
          class="pet-talk-toggle"
          :disabled="busy || view.privacy || !view.senses.microphone"
          @click="togglePetTalk"
        >
          {{ view.pet_talk ? t.senses.petTalk.stop : t.senses.petTalk.start }}
        </button>
      </div>
      <p v-if="view.pet_talk" class="pet-talk-listening" role="status">{{ t.senses.petTalk.listening }}</p>
      <div v-if="view.pet_talk_reply" class="detail" dir="auto">
        <p class="small muted">{{ t.senses.petTalk.replyLabel }}</p>
        <p class="pet-talk-reply">{{ view.pet_talk_reply }}</p>
      </div>
    </section>
  </template>
</template>
