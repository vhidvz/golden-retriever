<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from "vue";
import { api, errorCode, type ReplayView, type Workflow, type WorkflowDraft, type WorkflowStep, type WorkflowsView } from "~/lib/api";
import { fill, formatDate, formatNumber, formatTime } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

type BuilderKind = "open_app" | "activate" | "type_text" | "manual";
type BuilderStep = { kind: BuilderKind; app: string; frame: string; role: string; name: string; text: string; note: string };

const { lang, t } = useI18n();

const view = ref<WorkflowsView | null>(null);
const loadFailed = ref(false);
const error = ref<string | null>(null);
const busy = ref(false);
const recordingName = ref("");
const builderName = ref("");
const blankStep = (kind: BuilderKind): BuilderStep => ({ kind, app: "", frame: "", role: "", name: "", text: "", note: "" });
const builderSteps = ref<BuilderStep[]>([blankStep("open_app"), blankStep("manual")]);
const confirmingDelete = ref<number | null>(null);
const editingId = ref<number | null>(null);
// The draft being edited in the builder, so saving dismisses it (D-066).
const draftId = ref<number | null>(null);
let timer: number | undefined;
let alive = false;

const recording = computed(() => view.value?.recording ?? null);
const replay = computed<ReplayView | null>(() => view.value?.replay ?? null);
const workflows = computed<Workflow[]>(() => view.value?.workflows ?? []);
const drafts = computed<WorkflowDraft[]>(() => view.value?.drafts ?? []);
const canAddStep = computed(() => builderSteps.value.length < 8);

function errorText(code: string): string {
  return t.value.workflows.errors[code] ?? t.value.errors[code] ?? code;
}

function stepText(step: WorkflowStep): string {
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

function statusLabel(status: ReplayView["status"]): string {
  return t.value.workflows.replay.status[status] ?? status;
}

function lastRunText(workflow: Workflow): string {
  if (workflow.last_run === null) return t.value.workflows.list.neverRun;
  const time = `${formatDate(lang.value, workflow.last_run)} ${formatTime(lang.value, workflow.last_run)}`;
  return fill(t.value.workflows.list.lastRun, { time });
}

function historyText(run: Workflow["history"][number]): string {
  const when = `${formatDate(lang.value, run.ts)} ${formatTime(lang.value, run.ts)}`;
  const result = run.ok ? t.value.workflows.list.historyOk : t.value.workflows.list.historyFailed;
  const reason = run.error ? ` (${errorText(run.error)})` : "";
  return `${when} · ${result}${reason}`;
}

function recentHistory(workflow: Workflow): Workflow["history"] {
  return workflow.history.slice(-3).reverse();
}

function runsText(workflow: Workflow): string {
  return fill(t.value.workflows.list.runs, {
    runs: formatNumber(lang.value, workflow.runs),
    successes: formatNumber(lang.value, workflow.successes),
    failures: formatNumber(lang.value, workflow.failures),
  });
}

function replayFailReason(code: string): string {
  return errorText(code);
}

async function load(showFailure = false): Promise<void> {
  try {
    view.value = await api.workflowsState();
    loadFailed.value = false;
  } catch {
    if (showFailure && !view.value) loadFailed.value = true;
  }
}

async function tick(): Promise<void> {
  if (!alive) return;
  if (view.value && (view.value.recording || view.value.replay.active)) await load();
  if (alive) timer = window.setTimeout(tick, 700);
}

async function apply(work: Promise<WorkflowsView>): Promise<void> {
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

function startRecording(): void {
  void apply(api.workflowRecordStart(recordingName.value));
}

function stopRecording(): void {
  void apply(api.workflowRecordStop());
}

function cancelRecording(): void {
  void apply(api.workflowRecordCancel());
  recordingName.value = "";
}

function addStep(): void {
  if (!canAddStep.value) return;
  builderSteps.value.push(blankStep("manual"));
}

function removeStep(index: number): void {
  if (builderSteps.value.length <= 1) return;
  builderSteps.value.splice(index, 1);
}

function resetBuilder(): void {
  editingId.value = null;
  draftId.value = null;
  builderName.value = "";
  builderSteps.value = [blankStep("open_app"), blankStep("manual")];
}

function toBuilder(step: WorkflowStep): BuilderStep {
  const mapped = blankStep(step.kind);
  mapped.app = step.app;
  switch (step.kind) {
    case "manual":
      mapped.note = step.note;
      break;
    case "activate":
      mapped.frame = step.frame;
      mapped.role = step.role;
      mapped.name = step.name;
      break;
    case "type_text":
      mapped.frame = step.frame;
      mapped.role = step.role;
      mapped.name = step.name;
      mapped.text = step.text;
      break;
    case "open_app":
      break;
  }
  return mapped;
}

function startEdit(workflow: Workflow): void {
  editingId.value = workflow.id;
  draftId.value = null;
  builderName.value = workflow.name;
  builderSteps.value = workflow.steps.map(toBuilder);
  error.value = null;
}

/** Opens a watched draft in the builder; typed text waits for the person to fill in. */
function editDraft(draft: WorkflowDraft): void {
  editingId.value = null;
  draftId.value = draft.id;
  builderName.value = "";
  builderSteps.value = draft.steps.map(toBuilder);
  error.value = null;
}

function discardDraft(id: number): void {
  if (draftId.value === id) resetBuilder();
  void apply(api.workflowDraftDismiss(id));
}

function cancelEdit(): void {
  error.value = null;
  resetBuilder();
}

function saveRoutine(): void {
  const steps: WorkflowStep[] = builderSteps.value.map((step) => {
    switch (step.kind) {
      case "open_app":
        return { kind: "open_app", app: step.app.trim() };
      case "activate":
        return { kind: "activate", app: step.app.trim(), frame: step.frame.trim(), role: step.role.trim(), name: step.name.trim() };
      case "type_text":
        return {
          kind: "type_text",
          app: step.app.trim(),
          frame: step.frame.trim(),
          role: step.role.trim(),
          name: step.name.trim(),
          text: step.text,
        };
      case "manual":
        return { kind: "manual", app: step.app.trim(), note: step.note.trim() };
    }
  });
  const editing = editingId.value;
  const draft = draftId.value;
  const work = editing === null
    ? api.workflowSave(builderName.value, steps)
    : api.workflowUpdate(editing, builderName.value, steps);
  busy.value = true;
  error.value = null;
  work
    .then(async (next) => {
      if (draft !== null) {
        // The draft became a saved routine: dismiss it so it does not wait twice.
        try {
          view.value = await api.workflowDraftDismiss(draft);
        } catch {
          view.value = next;
        }
      } else {
        view.value = next;
      }
      resetBuilder();
    })
    .catch((e) => {
      error.value = errorText(errorCode(e));
    })
    .finally(() => {
      busy.value = false;
    });
}

function startReplay(workflow: Workflow): void {
  void apply(api.workflowReplay(workflow.id));
}

function startDryRun(workflow: Workflow): void {
  void apply(api.workflowDryRun(workflow.id));
}

function runDryRunLive(): void {
  const id = replay.value?.workflow_id;
  if (id == null) return;
  void apply(api.workflowReplay(id));
}

function continueReplay(): void {
  void apply(api.workflowReplayContinue());
}

function abortReplay(): void {
  void apply(api.workflowReplayAbort());
}

function askDelete(id: number): void {
  confirmingDelete.value = id;
}

function cancelDelete(): void {
  confirmingDelete.value = null;
}

function deleteWorkflow(id: number): void {
  confirmingDelete.value = null;
  if (editingId.value === id) resetBuilder();
  void apply(api.workflowDelete(id));
}

onMounted(() => {
  alive = true;
  void load(true);
  timer = window.setTimeout(tick, 700);
});

onUnmounted(() => {
  alive = false;
  if (timer !== undefined) {
    window.clearTimeout(timer);
    timer = undefined;
  }
});
</script>

<template>
  <section>
    <header class="page-head">
      <h1>{{ t.workflows.title }}</h1>
      <p class="muted">{{ t.workflows.intro }}</p>
      <p class="muted small">{{ t.workflows.privacyNote }}</p>
      <p class="muted small">{{ t.workflows.watchNote }}</p>
    </header>

    <p v-if="loadFailed" class="warn" role="alert">{{ t.workflows.loadFailed }}</p>
    <p v-if="error" class="warn" role="alert">{{ error }}</p>

    <div class="card">
      <h2>{{ t.workflows.record.title }}</h2>
      <p class="muted small">{{ t.workflows.record.intro }}</p>
      <p class="muted small">{{ t.workflows.record.hint }}</p>

      <div v-if="recording" role="status">
        <p>
          <strong>{{ fill(t.workflows.record.active, { name: recording.name }) }}</strong>
          · {{ fill(t.workflows.record.apps, { n: formatNumber(lang, recording.apps) }) }}
        </p>
        <div class="actions">
          <button type="button" :disabled="busy" @click="stopRecording">{{ t.workflows.record.stop }}</button>
          <button type="button" class="link" :disabled="busy" @click="cancelRecording">
            {{ t.workflows.record.cancel }}
          </button>
        </div>
      </div>

      <div v-else class="field-row">
        <label for="workflow-record-name">{{ t.workflows.record.nameLabel }}</label>
        <input
          id="workflow-record-name"
          v-model="recordingName"
          type="text"
          maxlength="120"
          :placeholder="t.workflows.record.namePlaceholder"
        />
        <button type="button" :disabled="busy || recordingName.trim().length === 0" @click="startRecording">
          {{ t.workflows.record.start }}
        </button>
      </div>
    </div>

    <div v-if="replay && (replay.active || replay.status === 'done' || replay.status === 'failed' || replay.status === 'stopped')" class="card" role="status" aria-live="polite">
      <h2>{{ replay.dry_run ? t.workflows.dryRun.title : t.workflows.replay.title }}: {{ replay.workflow_name ?? "" }}</h2>
      <p>
        <strong>{{ statusLabel(replay.status) }}</strong>
        <template v-if="replay.total_steps > 0">
          · {{ fill(t.workflows.replay.progress, {
            step: formatNumber(lang, Math.min(replay.step_index + 1, replay.total_steps)),
            total: formatNumber(lang, replay.total_steps),
          }) }}
        </template>
      </p>

      <template v-if="replay.status === 'waiting_manual' && replay.current?.kind === 'manual'">
        <p>{{ t.workflows.replay.current }}: {{ stepText(replay.current) }}</p>
        <p class="muted small">{{ fill(t.workflows.replay.waitingHint, { app: replay.current.app }) }}</p>
        <div class="actions">
          <button type="button" :disabled="busy" @click="continueReplay">{{ t.workflows.replay.continue }}</button>
          <button type="button" class="link" :disabled="busy" @click="abortReplay">{{ t.workflows.replay.abort }}</button>
        </div>
      </template>
      <template v-else-if="replay.active">
        <p v-if="replay.dry_run" class="muted small">{{ t.workflows.dryRun.activeHint }}</p>
        <p v-if="replay.current">{{ t.workflows.replay.current }}: {{ stepText(replay.current) }}</p>
        <div class="actions">
          <button type="button" class="link" :disabled="busy" @click="abortReplay">{{ t.workflows.replay.abort }}</button>
        </div>
      </template>
      <template v-else-if="replay.status === 'done' && replay.dry_run">
        <p class="ok">{{ t.workflows.dryRun.doneHint }}</p>
        <div class="actions">
          <button type="button" class="dry-run-live" :disabled="busy" @click="runDryRunLive">
            {{ t.workflows.dryRun.startLive }}
          </button>
        </div>
      </template>
      <p v-else-if="replay.status === 'done'" class="ok">{{ t.workflows.replay.doneHint }}</p>
      <p v-else-if="replay.status === 'stopped'" class="muted">{{ t.workflows.replay.stoppedHint }}</p>
      <p v-else-if="replay.status === 'failed' && replay.dry_run" class="warn">
        {{ fill(t.workflows.dryRun.failedHint, { reason: replayFailReason(replay.error ?? "internal") }) }}
      </p>
      <p v-else-if="replay.status === 'failed'" class="warn">
        {{ fill(t.workflows.replay.failedHint, { reason: replayFailReason(replay.error ?? "internal") }) }}
      </p>
    </div>

    <div v-if="drafts.length > 0" class="card drafts">
      <h2>{{ t.workflows.drafts.title }}</h2>
      <p class="muted small">{{ t.workflows.drafts.intro }}</p>
      <ul class="workflows">
        <li v-for="draft in drafts" :key="draft.id" class="routine">
          <ol class="routine-steps">
            <li v-for="(step, index) in draft.steps" :key="index">{{ stepText(step) }}</li>
          </ol>
          <div class="actions">
            <button type="button" :disabled="busy" @click="editDraft(draft)">{{ t.workflows.drafts.edit }}</button>
            <button type="button" class="link" :disabled="busy" @click="discardDraft(draft.id)">
              {{ t.workflows.drafts.discard }}
            </button>
          </div>
        </li>
      </ul>
    </div>

    <div class="card">
      <h2>{{ editingId === null ? t.workflows.builder.title : t.workflows.builder.editTitle }}</h2>
      <p class="muted small">{{ t.workflows.builder.intro }}</p>
      <p class="muted small">{{ t.workflows.builder.accessibleHint }}</p>

      <div class="arg-field">
        <label for="workflow-builder-name">{{ t.workflows.builder.nameLabel }}</label>
        <input
          id="workflow-builder-name"
          v-model="builderName"
          type="text"
          maxlength="120"
          :placeholder="t.workflows.builder.namePlaceholder"
        />
      </div>

      <fieldset v-for="(step, index) in builderSteps" :key="index" class="arg-field">
        <legend>{{ fill(t.workflows.builder.step, { n: formatNumber(lang, index + 1) }) }}</legend>
        <label :for="`workflow-step-kind-${index}`">{{ t.workflows.builder.kindLabel }}</label>
        <select :id="`workflow-step-kind-${index}`" v-model="step.kind">
          <option value="open_app">{{ t.workflows.builder.openApp }}</option>
          <option value="activate">{{ t.workflows.builder.activate }}</option>
          <option value="type_text">{{ t.workflows.builder.typeText }}</option>
          <option value="manual">{{ t.workflows.builder.manual }}</option>
        </select>
        <label :for="`workflow-step-app-${index}`">{{ t.workflows.builder.appLabel }}</label>
        <input
          :id="`workflow-step-app-${index}`"
          v-model="step.app"
          type="text"
          maxlength="120"
          :placeholder="t.workflows.builder.appPlaceholder"
        />
        <template v-if="step.kind === 'activate' || step.kind === 'type_text'">
          <label :for="`workflow-step-frame-${index}`">{{ t.workflows.builder.frameLabel }}</label>
          <input
            :id="`workflow-step-frame-${index}`"
            v-model="step.frame"
            type="text"
            maxlength="120"
            :placeholder="t.workflows.builder.framePlaceholder"
          />
          <label :for="`workflow-step-role-${index}`">{{ t.workflows.builder.roleLabel }}</label>
          <input
            :id="`workflow-step-role-${index}`"
            v-model="step.role"
            type="text"
            maxlength="60"
            dir="ltr"
            :placeholder="t.workflows.builder.rolePlaceholder"
          />
          <label :for="`workflow-step-name-${index}`">{{ t.workflows.builder.controlNameLabel }}</label>
          <input
            :id="`workflow-step-name-${index}`"
            v-model="step.name"
            type="text"
            maxlength="240"
            :placeholder="t.workflows.builder.controlNamePlaceholder"
          />
        </template>
        <template v-if="step.kind === 'type_text'">
          <label :for="`workflow-step-text-${index}`">{{ t.workflows.builder.textLabel }}</label>
          <input
            :id="`workflow-step-text-${index}`"
            v-model="step.text"
            type="text"
            maxlength="2000"
            dir="auto"
            :placeholder="t.workflows.builder.textPlaceholder"
          />
        </template>
        <template v-if="step.kind === 'manual'">
          <label :for="`workflow-step-note-${index}`">{{ t.workflows.builder.noteLabel }}</label>
          <input
            :id="`workflow-step-note-${index}`"
            v-model="step.note"
            type="text"
            maxlength="240"
            :placeholder="t.workflows.builder.notePlaceholder"
          />
        </template>
        <button
          type="button"
          class="link"
          :disabled="builderSteps.length <= 1"
          @click="removeStep(index)"
        >
          {{ t.workflows.builder.remove }}
        </button>
      </fieldset>

      <p v-if="!canAddStep" class="muted small">{{ t.workflows.builder.limit }}</p>
      <div class="actions">
        <button type="button" class="link" :disabled="!canAddStep" @click="addStep">{{ t.workflows.builder.add }}</button>
        <button type="button" :disabled="busy || builderName.trim().length === 0" @click="saveRoutine">
          {{ editingId === null ? t.workflows.builder.save : t.workflows.builder.saveEdit }}
        </button>
        <button v-if="editingId !== null" type="button" class="link" :disabled="busy" @click="cancelEdit">
          {{ t.workflows.builder.cancelEdit }}
        </button>
      </div>
    </div>

    <div class="card">
      <h2>{{ t.workflows.list.title }}</h2>
      <p v-if="!view" class="muted">{{ t.common.loading }}</p>
      <p v-else-if="workflows.length === 0" class="muted">{{ t.workflows.list.empty }}</p>
      <ul v-else class="workflows">
        <li v-for="workflow in workflows" :key="workflow.id" class="routine">
          <div class="field-row">
            <strong class="grow"
              >{{ workflow.name }}
              <span class="muted small">#{{ formatNumber(lang, workflow.id) }}</span></strong
            >
            <button
              type="button"
              class="link"
              :disabled="busy || !!replay?.active"
              @click="startEdit(workflow)"
            >
              {{ t.workflows.list.edit }}
            </button>
            <button
              type="button"
              :disabled="busy || !!replay?.active"
              @click="startReplay(workflow)"
            >
              {{ t.workflows.list.replay }}
            </button>
            <button
              type="button"
              class="dry-run"
              :disabled="busy || !!replay?.active"
              @click="startDryRun(workflow)"
            >
              {{ t.workflows.dryRun.button }}
            </button>
            <template v-if="confirmingDelete === workflow.id">
              <span class="small">{{ t.workflows.list.confirmDelete }}</span>
              <button type="button" :disabled="busy" @click="deleteWorkflow(workflow.id)">
                {{ t.workflows.list.deleteYes }}
              </button>
              <button type="button" class="link" :disabled="busy" @click="cancelDelete">
                {{ t.workflows.list.deleteNo }}
              </button>
            </template>
            <button
              v-else
              type="button"
              class="link"
              :disabled="busy || !!replay?.active"
              @click="askDelete(workflow.id)"
            >
              {{ t.workflows.list.delete }}
            </button>
          </div>
          <ol class="routine-steps">
            <li v-for="(step, index) in workflow.steps" :key="index">{{ stepText(step) }}</li>
          </ol>
          <p v-if="workflow.context.start_app || workflow.outcome" class="muted small">
            <template v-if="workflow.context.start_app">
              {{ fill(t.workflows.list.context, { app: workflow.context.start_app }) }}
            </template>
            <template v-if="workflow.context.start_app && workflow.outcome"> · </template>
            <template v-if="workflow.outcome">
              {{ fill(t.workflows.list.outcome, { app: workflow.outcome.app }) }}
            </template>
          </p>
          <p class="muted small">{{ runsText(workflow) }} · {{ lastRunText(workflow) }}</p>
          <p v-if="workflow.history.length === 0" class="muted small">{{ t.workflows.list.historyEmpty }}</p>
          <div v-else>
            <p class="muted small">{{ t.workflows.list.history }}</p>
            <ul class="routine-history">
              <li v-for="(run, index) in recentHistory(workflow)" :key="index" class="small">
                {{ historyText(run) }}
              </li>
            </ul>
          </div>
        </li>
      </ul>
    </div>
  </section>
</template>
