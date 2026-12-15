<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { api, errorCode, type McpPermission, type McpServerView, type McpView } from "~/lib/api";
import { fill, formatTime } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

const { lang, t } = useI18n();

const view = ref<McpView | null>(null);
const loadFailed = ref(false);
const busy = ref(false);
const error = ref<string | null>(null);

const servers = computed(() => view.value?.servers ?? []);

function serverError(code: string | null): string {
  return code ? (t.value.apps.errors[code] ?? code) : "";
}

function stateWords(server: McpServerView): string {
  return t.value.apps.states[server.state] ?? server.state;
}

function transportWords(server: McpServerView): string {
  return server.transport === "local" ? t.value.apps.local : t.value.apps.remote;
}

function outcomeWords(outcome: string): string {
  return t.value.apps.outcomes[outcome] ?? outcome;
}

async function load(): Promise<void> {
  loadFailed.value = false;
  try {
    view.value = await api.mcpState();
  } catch {
    loadFailed.value = true;
  }
}

onMounted(load);

async function apply(work: Promise<McpView>): Promise<void> {
  busy.value = true;
  error.value = null;
  try {
    view.value = await work;
  } catch (e) {
    error.value = serverError(errorCode(e));
  } finally {
    busy.value = false;
  }
}

function refresh(): void {
  void apply(api.mcpRefresh());
}

/** One button: connect a saved server, retry one that is unreachable, or turn a live one off. */
function toggle(server: McpServerView): void {
  if (server.state === "connected") {
    void apply(api.mcpSetEnabled(server.name, false));
  } else {
    void apply(api.mcpSetEnabled(server.name, true));
  }
}

function turnOff(server: McpServerView): void {
  void apply(api.mcpSetEnabled(server.name, false));
}

function toggleLabel(server: McpServerView): string {
  if (server.state === "connected") return t.value.apps.disconnect;
  if (server.enabled) return t.value.common.retry;
  return t.value.apps.connect;
}

function setTool(server: string, tool: string, event: Event): void {
  const permission = (event.target as HTMLSelectElement).value as McpPermission;
  void apply(api.mcpSetTool(server, tool, permission));
}
</script>

<template>
  <header class="page-head">
    <h1>{{ t.apps.title }}</h1>
    <p class="muted">{{ t.apps.intro }}</p>
  </header>

  <p v-if="!view && loadFailed" role="alert" class="warn">{{ t.apps.errors.invalid }}</p>
  <p v-else-if="!view" class="muted">{{ t.common.loading }}</p>

  <template v-else>
    <p v-if="error" role="alert" class="warn">{{ error }}</p>
    <template v-if="view.error">
      <p role="alert" class="warn">{{ fill(t.apps.invalidFile, { path: view.file }) }}</p>
      <p class="muted small">{{ serverError(view.error) }}</p>
    </template>
    <div class="actions">
      <button :disabled="busy" @click="refresh">{{ t.apps.refresh }}</button>
    </div>

    <section v-if="!view.configured" class="card">
      <p>{{ t.apps.notConfigured }}</p>
      <p class="muted small" dir="auto">{{ fill(t.apps.file, { path: view.file }) }}</p>
      <p class="muted small">{{ t.apps.fileHint }}</p>
    </section>

    <template v-else>
      <section v-for="server in servers" :key="server.name" class="card">
        <div class="row-head">
          <div class="grow">
            <h2 dir="auto">{{ server.name }}</h2>
            <p class="muted small">{{ transportWords(server) }} · {{ stateWords(server) }}</p>
          </div>
          <template v-if="server.transport === 'local'">
            <button v-if="server.enabled && server.state !== 'connected'" :disabled="busy" @click="turnOff(server)">{{ t.apps.turnOff }}</button>
            <button :disabled="busy" @click="toggle(server)">{{ toggleLabel(server) }}</button>
          </template>
        </div>
        <p v-if="server.transport === 'remote'" class="muted small">{{ t.apps.remoteNotBuilt }}</p>
        <p v-if="server.error" role="alert" class="warn small">{{ serverError(server.error) }}</p>

        <h3>{{ t.apps.tools }}</h3>
        <p v-if="server.tools.length === 0" class="muted">{{ t.apps.noTools }}</p>
        <ul v-else class="known">
          <li v-for="tool in server.tools" :key="tool.name">
            <div class="grow">
              <strong dir="auto">{{ tool.name }}</strong>
              <p v-if="tool.description" class="muted small" dir="auto">{{ tool.description }}</p>
              <p v-if="tool.permission === 'ask'" class="warn small">{{ t.apps.askNotBuilt }}</p>
            </div>
            <select :value="tool.permission" :disabled="busy" :aria-label="tool.name" @change="setTool(server.name, tool.name, $event)">
              <option value="allow">{{ t.apps.permissions.allow }}</option>
              <option value="ask">{{ t.apps.permissions.ask }}</option>
              <option value="deny">{{ t.apps.permissions.deny }}</option>
            </select>
          </li>
        </ul>
      </section>

      <section class="card">
        <h2>{{ t.apps.callLog }}</h2>
        <p v-if="view.calls.length === 0" class="muted">{{ t.apps.noCalls }}</p>
        <ul v-else class="known">
          <li v-for="(call, index) in [...view.calls].reverse()" :key="index">
            <span class="grow" dir="auto">{{ call.server }} · {{ call.tool }}</span>
            <span class="muted small">{{ formatTime(lang, call.at) }}</span>
            <span class="muted small">{{ outcomeWords(call.outcome) }}</span>
          </li>
        </ul>
      </section>

      <p class="muted small" dir="auto">{{ fill(t.apps.file, { path: view.file }) }}</p>
      <p class="muted small">{{ t.apps.fileHint }}</p>
    </template>
  </template>
</template>
