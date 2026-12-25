<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { api, errorCode, type Language, type MonitorOption, type SetupInfo, type UpdateView } from "~/lib/api";
import { fill, formatNumber, isolate } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

const LANGUAGES: Array<{ code: Language; label: string }> = [
  { code: "en", label: "English" },
  { code: "fa", label: "فارسی" },
];

const { lang, t, setLanguage } = useI18n();
const info = ref<SetupInfo | null>(null);
const dogError = ref(false);
const monitorError = ref(false);
const monitors = computed(() => info.value?.monitors ?? []);
const update = ref<UpdateView | null>(null);
const updateBusy = ref(false);
const updateError = ref<string | null>(null);

/** The sentence for a known invalid reason; the raw reason code never reaches the person. */
const paymentSetupDetail = computed(() => {
  const setup = info.value?.payment_gateway;
  if (setup?.state !== "invalid") return null;
  return t.value.settings.setupReason[setup.reason] ?? null;
});

async function toggleDog(event: Event): Promise<void> {
  const input = event.target as HTMLInputElement;
  const wanted = input.checked;
  dogError.value = false;
  try {
    const saved = await api.setShowDesktopDog(wanted);
    if (info.value) info.value.show_desktop_dog = saved;
  } catch {
    dogError.value = true;
    input.checked = info.value?.show_desktop_dog ?? !wanted;
  }
}

async function chooseMonitor(event: Event): Promise<void> {
  const select = event.target as HTMLSelectElement;
  const wanted = select.value;
  monitorError.value = false;
  try {
    const saved = await api.setDogMonitor(wanted);
    if (info.value) info.value.dog_monitor = saved;
  } catch {
    monitorError.value = true;
    select.value = info.value?.dog_monitor ?? "";
  }
}

function monitorLabel(monitor: MonitorOption, index: number): string {
  if (monitor.name) return monitor.name;
  return fill(t.value.settings.desktopDogMonitorDisplay, {
    n: formatNumber(lang.value, index + 1),
    width: formatNumber(lang.value, monitor.width),
    height: formatNumber(lang.value, monitor.height),
  });
}

function updateErrorText(): string {
  const code = updateError.value ?? update.value?.error;
  if (!code) return "";
  return t.value.settings.updateErrors[code] ?? t.value.errors[code] ?? t.value.errors.internal ?? code;
}

async function checkUpdates(): Promise<void> {
  if (updateBusy.value) return;
  updateBusy.value = true;
  updateError.value = null;
  try {
    update.value = await api.updateCheck();
  } catch (error) {
    updateError.value = errorCode(error);
  } finally {
    updateBusy.value = false;
  }
}

async function downloadUpdate(): Promise<void> {
  if (updateBusy.value) return;
  updateBusy.value = true;
  updateError.value = null;
  try {
    update.value = await api.updateDownload();
  } catch (error) {
    updateError.value = errorCode(error);
  } finally {
    updateBusy.value = false;
  }
}

async function openInstaller(): Promise<void> {
  if (updateBusy.value) return;
  updateBusy.value = true;
  updateError.value = null;
  try {
    update.value = await api.updateOpenInstaller();
  } catch (error) {
    updateError.value = errorCode(error);
  } finally {
    updateBusy.value = false;
  }
}

onMounted(() => {
  api
    .setupInfo()
    .then((value) => {
      info.value = value;
    })
    .catch(() => {});
  if (typeof api.updateState === "function") {
    Promise.resolve(api.updateState())
      .then((value) => {
        if (value) update.value = value;
      })
      .catch(() => {});
  }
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
    <h2>{{ t.settings.desktopDog }}</h2>
    <label class="field-row">
      <input type="checkbox" :checked="info.show_desktop_dog" @change="toggleDog" />
      {{ t.settings.desktopDogShow }}
    </label>
    <p class="muted small">{{ t.settings.desktopDogHint }}</p>
    <label v-if="monitors.length > 1" class="field-row">
      <span>{{ t.settings.desktopDogMonitor }}</span>
      <select :value="info.dog_monitor ?? ''" :aria-label="t.settings.desktopDogMonitor" @change="chooseMonitor">
        <option value="">{{ t.settings.desktopDogMonitorPrimary }}</option>
        <option v-for="(monitor, index) in monitors" :key="monitor.id" :value="monitor.id">
          {{ monitorLabel(monitor, index) }}
        </option>
      </select>
    </label>
    <p v-if="monitorError" role="alert" class="warn small">{{ t.settings.desktopDogMonitorError }}</p>
    <p v-if="dogError" role="alert" class="warn small">{{ t.settings.desktopDogError }}</p>
    <p class="muted small">{{ t.settings.credits }}</p>
  </section>

  <section v-if="update" class="card">
    <h2>{{ t.settings.updates }}</h2>
    <p class="muted small">{{ fill(t.settings.updatesVersion, { version: isolate(update.current_version) }) }}</p>
    <p class="muted small">{{ t.settings.updatesSetup[update.setup] ?? update.setup }}</p>
    <div class="actions">
      <button :disabled="updateBusy || update.state === 'checking' || update.state === 'downloading'" @click="checkUpdates">
        {{ t.settings.updatesCheck }}
      </button>
      <button v-if="update.state === 'available'" :disabled="updateBusy" @click="downloadUpdate">
        {{ t.settings.updatesDownload }}
      </button>
      <button v-if="update.state === 'downloaded'" :disabled="updateBusy" @click="openInstaller">
        {{ t.settings.updatesOpen }}
      </button>
    </div>
    <p v-if="update.state === 'up_to_date'" class="ok">
      {{ fill(t.settings.updatesUpToDate, { version: isolate(update.latest_version ?? update.current_version) }) }}
    </p>
    <div v-if="update.state === 'available' || update.state === 'downloading'">
      <p>{{ fill(t.settings.updatesAvailable, { version: isolate(update.latest_version ?? "") }) }}</p>
      <p v-if="update.notes" class="muted small" dir="auto">{{ update.notes }}</p>
      <p v-if="update.size" class="muted small">
        {{ fill(t.settings.updatesSize, { size: formatNumber(lang, Math.max(1, Math.round(update.size / 1024))) }) }}
      </p>
    </div>
    <p v-if="update.state === 'downloading'" class="muted small">{{ t.settings.updatesDownloading }}</p>
    <p v-if="update.state === 'downloaded'" class="ok">{{ t.settings.updatesDownloaded }}</p>
    <p v-if="updateErrorText()" role="alert" class="warn small">{{ updateErrorText() }}</p>
    <p class="muted small">{{ t.settings.updatesHint }}</p>
  </section>

  <section v-if="info" class="card">
    <h2>{{ t.settings.connections }}</h2>
    <dl class="facts">
      <dt>{{ t.settings.modelGateway }}</dt>
      <dd>{{ t.settings.setup[info.model_gateway.state] }}</dd>
      <dt>{{ t.settings.paymentGateway }}</dt>
      <dd>{{ t.settings.setup[info.payment_gateway.state] }}</dd>
      <dt>{{ t.settings.identity }}</dt>
      <dd>{{ t.settings.setup[info.identity.state] }}</dd>
    </dl>
    <p v-if="paymentSetupDetail" class="warn small">{{ paymentSetupDetail }}</p>
    <p class="muted small">
      {{ fill(t.settings.settingsFile, { path: isolate(info.settings_file) }) }}
      <template v-if="!info.settings_file_exists">{{ t.settings.settingsFileMissing }}</template>
    </p>
  </section>
</template>
