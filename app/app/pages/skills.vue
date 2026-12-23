<script setup lang="ts">
import { computed, onMounted, reactive, ref } from "vue";
import {
  api,
  errorCode,
  type HabitAnswerView,
  type HelperPreview,
  type HelperView,
  type PrivateSkill,
  type SkillOutcome,
  type SkillPolicy,
  type SkillResult,
  type SkillsState,
  type SkillView,
} from "~/lib/api";
import { fill, isolate, formatNumber } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

type Approval = Extract<SkillOutcome, { state: "needs_approval" }>;

const { lang, t } = useI18n();

const state = ref<SkillsState | null>(null);
const loadFailed = ref(false);
const error = ref<string | null>(null);
const busy = ref(false);

const chosen = ref("");
const fields = ref<Record<string, string>>({});
const approval = ref<Approval | null>(null);
const remember = ref(false);

const helperFields = ref<Record<string, Record<string, string>>>({});
const previews = ref<Record<string, HelperPreview>>({});
const helperApproval = ref<{
  name: string;
  values: Record<string, string>;
  arguments: Record<string, unknown>;
  argv: string[];
  cwd: string;
  sandbox: boolean;
} | null>(null);

const privateSkills = computed(() => state.value?.private_skills ?? []);
const skillForm = reactive({ id: null as number | null, title: "", description: "", body: "" });
const deletingSkill = ref<number | null>(null);
const skillFormReady = computed(() => skillForm.title.trim().length > 0 && skillForm.body.trim().length > 0);

/** The eight skills the Try card runs; helpers run from their own section. */
const runnable = computed(() => (state.value?.skills ?? []).filter((skill) => skill.name !== "run_helper"));
const helpersDenied = computed(() => (state.value?.skills ?? []).some((skill) => skill.name === "run_helper" && skill.policy === "deny"));
const chosenSkill = computed(() => runnable.value.find((skill) => skill.name === chosen.value) ?? null);
const ready = computed(() => {
  const skill = chosenSkill.value;
  if (!skill || !skill.available) return false;
  return skill.arguments.every((argument) => (fields.value[argument] ?? "").trim().length > 0);
});

function skillName(name: string): string {
  return t.value.skills.catalog[name]?.name ?? name;
}

function skillWhat(name: string): string {
  return t.value.skills.catalog[name]?.what ?? "";
}

function argumentLabel(skill: string, argument: string): string {
  return t.value.skills.catalog[skill]?.args[argument] ?? argument;
}

function riskName(risk: string): string {
  return (t.value.skills.risks as Record<string, string>)[risk] ?? risk;
}

function errorText(code: string): string {
  return t.value.skills.errors[code] ?? t.value.errors[code] ?? t.value.errors.internal ?? "";
}

function resultText(result: SkillResult): string {
  const values: Record<string, string | number> = {};
  for (const [key, value] of Object.entries(result.data ?? {})) {
    values[key] = typeof value === "number" ? formatNumber(lang.value, value) : String(value ?? "");
  }
  const template = result.ok ? (t.value.skills.results[result.code] ?? t.value.notices.result.done) : errorText(result.code);
  return fill(template, values);
}

function wouldText(skill: string, arguments_: Record<string, unknown> | null | undefined): string {
  const values: Record<string, string> = {};
  for (const [key, value] of Object.entries(arguments_ ?? {})) values[key] = String(value ?? "");
  return fill(t.value.skills.would[skill] ?? "", values);
}

function standingText(answer: HabitAnswerView): string {
  return answer.apps.join(` ${t.value.skills.standing.then} `);
}

function helperError(code: string | null): string {
  return code ? (t.value.skills.helperErrors[code] ?? code) : "";
}

function helperValues(helper: HelperView): Record<string, string> {
  return helperFields.value[helper.name] ?? {};
}

function setHelperValue(helper: HelperView, argument: string, event: Event): void {
  const value = (event.target as HTMLInputElement).value;
  helperFields.value = { ...helperFields.value, [helper.name]: { ...helperValues(helper), [argument]: value } };
}

async function load(): Promise<void> {
  loadFailed.value = false;
  try {
    state.value = await api.skillsState();
  } catch {
    loadFailed.value = true;
  }
}

onMounted(load);

async function apply(work: Promise<SkillsState>): Promise<void> {
  busy.value = true;
  error.value = null;
  try {
    state.value = await work;
  } catch (e) {
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}

function setPolicy(skill: SkillView, event: Event): void {
  const policy = (event.target as HTMLSelectElement).value as SkillPolicy;
  // A deny closes an open confirmation for the same skill at once and withdraws it in the
  // shell; the shell refuses it too.
  if (policy === "deny" && approval.value?.skill === skill.name) void cancelApproval();
  void apply(api.skillPolicy(skill.name, policy));
}

async function addFolder(): Promise<void> {
  error.value = null;
  try {
    const path = await api.pickFolder();
    if (!path) return;
    await apply(api.skillFolderAdd(path));
  } catch (e) {
    error.value = errorText(errorCode(e));
  }
}

function removeFolder(path: string): void {
  void apply(api.skillFolderRemove(path));
}

function revokeCommand(command: string): void {
  void apply(api.skillCommandRevoke(command));
}

function revokeStanding(key: string): void {
  void apply(api.habitRevoke(key));
}

function choose(): void {
  fields.value = {};
  void cancelApproval();
  remember.value = false;
}

/** Withdraws the matching waiting approval; hiding the card alone would leave it live. */
async function cancelApproval(): Promise<void> {
  const current = approval.value;
  if (!current) return;
  try {
    await api.skillApprovalRevoke(current.skill, current.arguments);
    approval.value = null;
  } catch (e) {
    error.value = errorText(errorCode(e));
  }
}

async function cancelHelper(): Promise<void> {
  const current = helperApproval.value;
  if (!current) return;
  try {
    await api.skillApprovalRevoke("run_helper", current.arguments);
    helperApproval.value = null;
  } catch (e) {
    error.value = errorText(errorCode(e));
  }
}

async function run(): Promise<void> {
  if (!chosenSkill.value || !ready.value) return;
  busy.value = true;
  error.value = null;
  try {
    const outcome = await api.skillRun(chosen.value, fields.value);
    if (outcome.state === "needs_approval") {
      // The shell has one pending slot: the new approval owns it, so an older helper card
      // on this page no longer names it.
      helperApproval.value = null;
      approval.value = outcome;
      remember.value = false;
    } else {
      approval.value = null;
      state.value = { ...state.value!, last: outcome.result, can_undo: state.value!.can_undo || outcome.result.can_undo };
    }
  } catch (e) {
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}

async function confirmRun(): Promise<void> {
  if (!approval.value) return;
  busy.value = true;
  error.value = null;
  try {
    const remembered = remember.value;
    const outcome = await api.skillConfirm(approval.value.skill, approval.value.arguments, remembered);
    approval.value = null;
    if (outcome.state === "done") {
      state.value = { ...state.value!, last: outcome.result, can_undo: state.value!.can_undo || outcome.result.can_undo };
      // A remembered command joins the approved list in the shell; read it back so the list
      // and the last result agree with what was stored.
      if (remembered) state.value = await api.skillsState();
    }
  } catch (e) {
    approval.value = null;
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}

async function undo(): Promise<void> {
  busy.value = true;
  error.value = null;
  try {
    const result = await api.skillUndo();
    state.value = { ...state.value!, last: result, can_undo: false };
  } catch (e) {
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}

function resetSkillForm(): void {
  skillForm.id = null;
  skillForm.title = "";
  skillForm.description = "";
  skillForm.body = "";
  deletingSkill.value = null;
}

function editPrivateSkill(skill: PrivateSkill): void {
  deletingSkill.value = null;
  skillForm.id = skill.id;
  skillForm.title = skill.title;
  skillForm.description = skill.description;
  skillForm.body = skill.body;
}

async function savePrivateSkill(): Promise<void> {
  if (!skillFormReady.value) return;
  busy.value = true;
  error.value = null;
  try {
    state.value = await api.privateSkillSave({
      id: skillForm.id,
      title: skillForm.title,
      description: skillForm.description,
      body: skillForm.body,
    });
    resetSkillForm();
  } catch (e) {
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}

async function deletePrivateSkill(skill: PrivateSkill): Promise<void> {
  if (deletingSkill.value !== skill.id) {
    deletingSkill.value = skill.id;
    return;
  }
  deletingSkill.value = null;
  busy.value = true;
  error.value = null;
  try {
    state.value = await api.privateSkillDelete(skill.id);
    if (skillForm.id === skill.id) resetSkillForm();
  } catch (e) {
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}

async function dryRun(helper: HelperView): Promise<void> {
  busy.value = true;
  error.value = null;
  try {
    const preview = await api.helperDryRun(helper.name, helperValues(helper));
    previews.value = { ...previews.value, [helper.name]: preview };
  } catch (e) {
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}

async function runHelper(helper: HelperView): Promise<void> {
  busy.value = true;
  error.value = null;
  try {
    const outcome = await api.helperRun(helper.name, helperValues(helper), false);
    if (outcome.state === "needs_approval") {
      const details = (outcome.details ?? {}) as { argv?: string[]; cwd?: string; sandbox?: boolean };
      // The new helper approval owns the shell's single pending slot.
      approval.value = null;
      remember.value = false;
      helperApproval.value = {
        name: helper.name,
        values: helperValues(helper),
        arguments: outcome.arguments,
        argv: details.argv ?? [],
        cwd: details.cwd ?? "",
        sandbox: Boolean(details.sandbox),
      };
    } else {
      state.value = { ...state.value!, last: outcome.result };
    }
  } catch (e) {
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}

async function confirmHelper(): Promise<void> {
  if (!helperApproval.value) return;
  busy.value = true;
  error.value = null;
  try {
    const outcome = await api.helperRun(helperApproval.value.name, helperApproval.value.values, true);
    helperApproval.value = null;
    if (outcome.state === "done") state.value = { ...state.value!, last: outcome.result };
  } catch (e) {
    helperApproval.value = null;
    error.value = errorText(errorCode(e));
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <header class="page-head">
    <h1>{{ t.skills.title }}</h1>
    <p class="muted">{{ t.skills.intro }}</p>
  </header>

  <p v-if="!state && loadFailed" role="alert" class="warn">{{ t.skills.loadFailed }}</p>
  <p v-else-if="!state" class="muted">{{ t.common.loading }}</p>

  <template v-else>
    <p v-if="error" role="alert" class="warn">{{ error }}</p>

    <section class="card">
      <h2>{{ t.skills.what }}</h2>
      <p class="muted">{{ t.skills.whatIntro }}</p>
      <ul class="known">
        <li v-for="skill in state.skills" :key="skill.name">
          <div class="grow">
            <strong>{{ skillName(skill.name) }}</strong>
            <p class="muted">{{ skillWhat(skill.name) }}</p>
            <p class="small muted">
              {{ riskName(skill.risk) }}
              <span v-if="skill.risk === 'sensitive'"> · {{ t.skills.alwaysAsks }}</span>
              <span v-if="!skill.available"> · {{ t.skills.unavailable }}</span>
            </p>
          </div>
          <select :value="skill.policy" :disabled="busy" :aria-label="skillName(skill.name)" @change="setPolicy(skill, $event)">
            <option v-if="skill.risk !== 'sensitive'" value="allow">{{ t.skills.policies.allow }}</option>
            <option value="ask">{{ t.skills.policies.ask }}</option>
            <option value="deny">{{ t.skills.policies.deny }}</option>
          </select>
        </li>
      </ul>
    </section>

    <section class="card">
      <h2>{{ t.skills.private.title }}</h2>
      <p class="muted">{{ t.skills.private.intro }}</p>
      <p class="muted small">{{ t.skills.private.warning }}</p>
      <p v-if="privateSkills.length === 0" class="muted">{{ t.skills.private.empty }}</p>
      <ul v-else class="known">
        <li v-for="skill in privateSkills" :key="skill.id">
          <div class="grow">
            <strong><bdi>{{ skill.title }}</bdi></strong>
            <span class="muted small"> · {{ t.skills.private.badge }}</span>
            <p v-if="skill.description" class="muted"><bdi>{{ skill.description }}</bdi></p>
            <details>
              <summary class="small muted">{{ t.skills.private.showBody }}</summary>
              <pre class="detail" dir="auto">{{ skill.body }}</pre>
            </details>
          </div>
          <button :disabled="busy" @click="editPrivateSkill(skill)">{{ t.skills.private.edit }}</button>
          <button :disabled="busy" @click="deletePrivateSkill(skill)">
            {{ deletingSkill === skill.id ? t.skills.private.confirmDelete : t.skills.private.delete }}
          </button>
        </li>
      </ul>
      <form class="skill-form" @submit.prevent="savePrivateSkill">
        <h3>{{ skillForm.id === null ? t.skills.private.formNew : t.skills.private.formEdit }}</h3>
        <label class="arg-field">
          <span>{{ t.skills.private.titleLabel }}</span>
          <input v-model="skillForm.title" name="title" dir="auto" maxlength="120" />
        </label>
        <label class="arg-field">
          <span>{{ t.skills.private.descriptionLabel }}</span>
          <textarea v-model="skillForm.description" name="description" dir="auto" rows="2" maxlength="500"></textarea>
        </label>
        <label class="arg-field">
          <span>{{ t.skills.private.bodyLabel }}</span>
          <textarea v-model="skillForm.body" name="body" dir="auto" rows="6"></textarea>
        </label>
        <div class="actions">
          <button type="submit" :disabled="busy || !skillFormReady">{{ t.skills.private.save }}</button>
          <button type="button" class="link" :disabled="busy" @click="resetSkillForm">{{ t.skills.private.cancel }}</button>
        </div>
      </form>
    </section>

    <section class="card">
      <h2>{{ t.skills.run.title }}</h2>
      <label class="arg-field">
        <span>{{ t.skills.run.choose }}</span>
        <select v-model="chosen" @change="choose">
          <option value="">{{ t.skills.run.choose }}</option>
          <option v-for="skill in runnable" :key="skill.name" :value="skill.name" :disabled="!skill.available">
            {{ skillName(skill.name) }}
          </option>
        </select>
      </label>
      <p v-if="chosenSkill && !chosenSkill.available" class="muted">{{ t.skills.run.unavailable }}</p>
      <template v-if="chosenSkill && chosenSkill.available">
        <label v-for="argument in chosenSkill.arguments" :key="argument" class="arg-field">
          <span>{{ argumentLabel(chosenSkill.name, argument) }}</span>
          <input v-model="fields[argument]" dir="auto" />
        </label>
        <button :disabled="busy || !ready" @click="run">{{ t.skills.run.run }}</button>
      </template>

      <div v-if="approval" class="confirm">
        <h3>{{ t.skills.confirm.title }}</h3>
        <p>{{ wouldText(approval.skill, approval.arguments) }}.</p>
        <pre v-if="approval.command" class="detail" dir="auto">{{ approval.command }}</pre>
        <label v-if="approval.can_remember" class="field-row">
          <input v-model="remember" type="checkbox" />
          {{ t.skills.confirm.remember }}
        </label>
        <p v-if="approval.can_remember" class="muted small">{{ t.skills.confirm.rememberWarning }}</p>
        <div class="actions">
          <button :disabled="busy" @click="confirmRun">{{ t.skills.confirm.run }}</button>
          <button class="link" :disabled="busy" @click="cancelApproval">{{ t.skills.confirm.cancel }}</button>
        </div>
      </div>
    </section>

    <section class="card">
      <h2>{{ t.skills.folders.title }}</h2>
      <p class="muted">{{ t.skills.folders.intro }}</p>
      <p v-if="state.folders.length === 0" class="muted">{{ t.skills.folders.empty }}</p>
      <ul v-else class="known">
        <li v-for="folder in state.folders" :key="folder">
          <span class="mono grow"><bdi>{{ folder }}</bdi></span>
          <button class="link" :disabled="busy" @click="removeFolder(folder)">{{ t.skills.folders.remove }}</button>
        </li>
      </ul>
      <button :disabled="busy" @click="addFolder">{{ t.skills.folders.add }}</button>
    </section>

    <section class="card">
      <h2>{{ t.skills.commands.title }}</h2>
      <p class="muted">{{ t.skills.commands.intro }}</p>
      <p v-if="state.commands.length === 0" class="muted">{{ t.skills.commands.empty }}</p>
      <ul v-else class="known">
        <li v-for="command in state.commands" :key="command">
          <span class="mono grow"><bdi>{{ command }}</bdi></span>
          <button class="link" :disabled="busy" @click="revokeCommand(command)">{{ t.skills.commands.revoke }}</button>
        </li>
      </ul>
      <p v-if="state.commands.length > 0" class="muted small">{{ t.skills.commands.warning }}</p>
    </section>

    <section v-if="state.standing.length > 0" class="card">
      <h2>{{ t.skills.standing.title }}</h2>
      <p class="muted">{{ t.skills.standing.intro }}</p>
      <ul class="known">
        <li v-for="answer in state.standing" :key="answer.key">
          <span class="grow"><bdi>{{ standingText(answer) }}</bdi></span>
          <span class="muted">{{ answer.answer === "always" ? t.skills.standing.always : t.skills.standing.never }}</span>
          <button class="link" :disabled="busy" @click="revokeStanding(answer.key)">{{ t.skills.standing.revoke }}</button>
        </li>
      </ul>
    </section>

    <section class="card">
      <h2>{{ t.skills.helpers.title }}</h2>
      <p class="muted">{{ t.skills.helpers.intro }}</p>
      <p v-if="helpersDenied" role="alert" class="warn">{{ t.skills.errors.denied }}</p>
      <p v-if="state.helpers.length === 0" class="muted">{{ t.skills.helpers.empty }}</p>
      <ul v-else class="known">
        <li v-for="helper in state.helpers" :key="helper.file" class="helper-row">
          <div class="grow">
            <strong><bdi>{{ helper.name }}</bdi></strong>
            <p v-if="helper.description" class="muted"><bdi>{{ helper.description }}</bdi></p>
            <p class="small muted">{{ fill(t.skills.helpers.risk, { risk: riskName(helper.risk) }) }}</p>
            <p v-if="helper.sandbox" class="small muted">
              {{ helper.sandbox_available ? t.skills.helpers.sandbox : helperError("sandbox_unavailable") }}
            </p>
            <p v-if="helper.error" role="alert" class="warn">{{ helperError(helper.error) }}</p>
            <template v-else>
              <label v-for="argument in helper.arguments" :key="argument" class="arg-field">
                <span>{{ argument }}</span>
                <input
                  :value="helperValues(helper)[argument] ?? ''"
                  dir="auto"
                  @input="setHelperValue(helper, argument, $event)"
                />
              </label>
              <div class="actions">
                <button :disabled="busy || helpersDenied" @click="dryRun(helper)">{{ t.skills.helpers.dry }}</button>
                <button :disabled="busy || helpersDenied" @click="runHelper(helper)">{{ t.skills.helpers.run }}</button>
              </div>
              <div v-if="previews[helper.name]">
                <p class="small muted">{{ t.skills.helpers.preview }}</p>
                <pre class="detail" dir="auto">{{ previews[helper.name]?.argv.join(" ") }}</pre>
                <p class="small muted">{{ fill(t.skills.helpers.cwd, { path: isolate(previews[helper.name]?.cwd ?? "") }) }}</p>
              </div>
            </template>
          </div>
        </li>
      </ul>

      <div v-if="helperApproval" class="confirm">
        <h3>{{ t.skills.helpers.confirm }}</h3>
        <pre class="detail" dir="auto">{{ helperApproval.argv.join(" ") }}</pre>
        <p class="small muted">{{ fill(t.skills.helpers.cwd, { path: isolate(helperApproval.cwd) }) }}</p>
        <p v-if="helperApproval.sandbox" class="small muted">{{ t.skills.helpers.sandbox }}</p>
        <div class="actions">
          <button :disabled="busy" @click="confirmHelper">{{ t.skills.helpers.run }}</button>
          <button class="link" :disabled="busy" @click="cancelHelper">{{ t.skills.confirm.cancel }}</button>
        </div>
      </div>
    </section>

    <section v-if="state.last || state.can_undo" class="card">
      <h2>{{ t.skills.last.title }}</h2>
      <template v-if="state.last">
        <p :class="state.last.ok ? 'ok' : 'warn'">{{ resultText(state.last) }}</p>
        <pre v-if="state.last.detail" class="detail" dir="auto">{{ state.last.detail }}</pre>
      </template>
      <button v-if="state.can_undo" :disabled="busy" @click="undo">{{ t.skills.last.undo }}</button>
    </section>
  </template>
</template>
