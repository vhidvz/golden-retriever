<script setup lang="ts">
import { computed, onMounted, ref } from "vue";
import { api, errorCode, type AiOverview, type RuntimeView, type SpendingQuoteView, type UsageRecordView } from "~/lib/api";
import { fill, formatCents, formatMicroUsd, formatNumber, isolate } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

type Target = { route: "local" | "remote"; model: string };
type Choice = { key: string; label: string; target: Target };

const { lang, t } = useI18n();

const overview = ref<AiOverview | null>(null);
const busy = ref(false);
const target = ref("");
const prompt = ref("");
const answer = ref("");
const failure = ref<string | null>(null);
// SC-22: a credit refusal carries the reservation it needed, in micro-dollars.
const requiredMicroUsd = ref<number | null>(null);
const running = ref(false);
const toolLines = ref<string[]>([]);
const recent = ref<UsageRecordView[]>([]);
const sentRoute = ref<"local" | "remote" | null>(null);
// D-068: a paid request past the local pocket-money ceiling waits here for a choice.
const blocked = ref<SpendingQuoteView | null>(null);
const spendingBusy = ref(false);
// Totals across the turn's rounds: a tool turn asks the model more than once.
const totals = ref({ prompt: 0, completion: 0, cost: 0, costKnown: true, seen: false });
let requestId: string | null = null;
const runtime = ref<RuntimeView | null>(null);
const runtimeBusy = ref(false);
const runtimeError = ref<string | null>(null);
const pendingPrune = ref<string | null>(null);

const usageLine = computed(() => {
  const sum = totals.value;
  if (!sum.seen) return null;
  const tokens = fill(t.value.models.usage, {
    prompt: formatNumber(lang.value, sum.prompt),
    completion: formatNumber(lang.value, sum.completion),
  });
  if (sentRoute.value === "local") return tokens;
  if (!sum.costKnown) return `${tokens} · ${t.value.models.costUnknown}`;
  return `${tokens} · ${fill(t.value.models.cost, { amount: formatMicroUsd(lang.value, sum.cost) })}`;
});

function loadRecent(): void {
  api
    .usageRecent(20)
    .then((records) => {
      recent.value = records;
    })
    .catch(() => {});
}

function refresh(): void {
  busy.value = true;
  api
    .aiRefresh()
    .then((value) => {
      // The first read's failure is over; a failed answer below keeps its own words.
      if (overview.value === null) failure.value = null;
      overview.value = value;
    })
    .catch(() => {
      failure.value = "internal";
    })
    .finally(() => {
      busy.value = false;
    });
  loadRecent();
  loadRuntime();
}

/**
 * SC-66: the shell refreshed the list before it sent `model_gone`, so reading the overview
 * returns the refreshed cache without another network call. A target that is gone is no
 * longer a choice, so it is cleared rather than left selected.
 */
function adoptRefreshedList(): void {
  api
    .aiOverview()
    .then((value) => {
      overview.value = value;
      if (target.value && !targets.value.some((x) => x.key === target.value)) target.value = "";
    })
    .catch(() => {});
}

function loadRuntime(): void {
  if (typeof api.runtimeState !== "function") return;
  Promise.resolve(api.runtimeState())
    .then((value) => {
      if (value) runtime.value = value;
    })
    .catch(() => {});
}

async function runtimeAction(action: () => Promise<RuntimeView>): Promise<void> {
  if (runtimeBusy.value) return;
  runtimeBusy.value = true;
  runtimeError.value = null;
  try {
    runtime.value = await action();
  } catch (error) {
    runtimeError.value = errorCode(error);
  } finally {
    runtimeBusy.value = false;
  }
}

function acceptRuntimeLicense(event: Event): void {
  const accepted = (event.target as HTMLInputElement).checked;
  void runtimeAction(() => api.runtimeAcceptLicense(accepted));
}

function acceptOfferLicense(name: string, event: Event): void {
  const accepted = (event.target as HTMLInputElement).checked;
  void runtimeAction(() => api.runtimeAcceptModel(name, accepted));
}

function setupRuntime(): void {
  void runtimeAction(() => (runtime.value?.state === "stopped" ? api.runtimeStart() : api.runtimeSetup()));
}

function stopRuntime(): void {
  void runtimeAction(() => api.runtimeStop());
}

function removeRuntime(): void {
  void runtimeAction(() => api.runtimeRemove());
}

function pullModel(name: string): void {
  void runtimeAction(() => api.runtimePullModel(name));
}

function pruneModel(name: string): void {
  pendingPrune.value = null;
  void runtimeAction(() => api.runtimePruneModel(name, true));
}

function runtimeErrorText(): string {
  const code = runtimeError.value ?? runtime.value?.error;
  if (!code) return "";
  return t.value.models.runtimeErrors[code] ?? t.value.errors[code] ?? t.value.errors.internal ?? code;
}

onMounted(() => {
  api
    .aiOverview()
    .then((value) => {
      overview.value = value;
    })
    .catch(() => {
      failure.value = "internal";
    });
  refresh();
  loadRuntime();
});

const localModels = computed(() => overview.value?.local.models.filter((m) => !m.remote) ?? []);
const remoteListed = computed(() => overview.value?.local.models.filter((m) => m.remote) ?? []);
const cloudModels = computed(() => overview.value?.gateway.models.filter((m) => m.access === "time_pass") ?? []);
const providerModels = computed(() => overview.value?.gateway.models.filter((m) => m.access === "metered") ?? []);

// Only a ready route is offered to try: a blocked one would fail on send.
const targets = computed<Choice[]>(() => {
  const view = overview.value;
  if (!view) return [];
  return [
    ...(view.routes.local.state === "ready"
      ? localModels.value.map((m) => ({
          key: `local:${m.name}`,
          label: `${t.value.models.local} · ${m.name}`,
          target: { route: "local" as const, model: m.name },
        }))
      : []),
    ...(view.routes.time_pass.state === "ready"
      ? cloudModels.value.map((m) => ({
          key: `remote:${m.id}`,
          label: `${t.value.models.cloud} · ${m.name}`,
          target: { route: "remote" as const, model: m.id },
        }))
      : []),
    ...(view.routes.metered.state === "ready"
      ? providerModels.value.map((m) => ({
          key: `remote:${m.id}`,
          label: `${t.value.models.providers} · ${m.name}`,
          target: { route: "remote" as const, model: m.id },
        }))
      : []),
  ];
});

/** Asks the shell whether this request would cross the pocket-money ceiling and, if so,
 *  replaces the error with the notice that offers the local route or a one-tap raise. */
function offerCeiling(target: { route: "local" | "remote"; model: string }, text: string, fallback: string): void {
  if (target.route !== "remote") {
    failure.value = fallback;
    return;
  }
  api
    .spendingQuote(target.route, target.model, text)
    .then((quote) => {
      if (!quote.allowed) {
        blocked.value = quote;
        failure.value = null;
      } else {
        failure.value = fallback;
      }
    })
    .catch(() => {
      failure.value = fallback;
    });
}

async function send(): Promise<void> {
  const chosen = targets.value.find((x) => x.key === target.value);
  const text = prompt.value.trim();
  if (!chosen || !text) return;
  if (chosen.target.route === "remote") {
    try {
      const quote = await api.spendingQuote(chosen.target.route, chosen.target.model, text);
      if (!quote.allowed) {
        blocked.value = quote;
        return;
      }
    } catch {
      // The shell enforces the same ceiling when the request starts.
    }
  }
  startChat(chosen, text);
}

function startChat(chosen: Choice, text: string): void {
  blocked.value = null;
  answer.value = "";
  totals.value = { prompt: 0, completion: 0, cost: 0, costKnown: true, seen: false };
  toolLines.value = [];
  sentRoute.value = chosen.target.route;
  failure.value = null;
  requiredMicroUsd.value = null;
  running.value = true;
  api
    .aiChat(chosen.target, text, (event) => {
      switch (event.type) {
        case "delta":
          answer.value += event.text;
          break;
        case "usage": {
          const sum = totals.value;
          sum.prompt += event.prompt_tokens;
          sum.completion += event.completion_tokens;
          if (chosen.target.route !== "local") {
            if (event.cost_micro_usd === null) sum.costKnown = false;
            else sum.cost += event.cost_micro_usd;
          }
          sum.seen = true;
          break;
        }
        case "tool_used":
          toolLines.value.push(event.name.startsWith("mcp_") ? t.value.models.toolUsedApp : t.value.models.toolUsed);
          break;
        case "failed":
          failure.value = event.code;
          requiredMicroUsd.value = event.required_micro_usd ?? null;
          running.value = false;
          // SC-66: the model answered 404 and is no longer offered; show the refreshed list.
          if (event.code === "model_gone") adoptRefreshedList();
          if (event.code === "spending_ceiling") offerCeiling(chosen.target, text, event.code);
          // A refused, cut or stopped round still leaves a row to show.
          loadRecent();
          break;
        case "finished":
          running.value = false;
          loadRecent();
          break;
        case "started":
          break;
      }
    })
    .then((id) => {
      requestId = id;
    })
    .catch((e) => {
      const code = errorCode(e);
      failure.value = code;
      running.value = false;
      if (code === "spending_ceiling") offerCeiling(chosen.target, text, code);
    });
}

const localTarget = computed(() => targets.value.find((x) => x.target.route === "local") ?? null);

function useLocalForBlocked(): void {
  const local = localTarget.value;
  const text = prompt.value.trim();
  if (!local || !text) return;
  target.value = local.key;
  blocked.value = null;
  startChat(local, text);
}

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

/** The failure in the reader's words; a credit refusal with an amount says what it needs. */
const failureMessage = computed(() => {
  const code = failure.value;
  if (!code) return null;
  const required = requiredMicroUsd.value;
  if (code === "credits_required" && required !== null) {
    // Round the required micro-dollars up to the next cent: the person must be able to afford it.
    const words = t.value.errors.credits_required_with_amount ?? t.value.errors.internal ?? "";
    return fill(words, { amount: formatCents(lang.value, Math.ceil(required / 10_000)) });
  }
  return t.value.errors[code] ?? t.value.errors.internal;
});

/** The settlement in words; a local answer is free, a remote refusal was never charged. */
function settlementWords(record: UsageRecordView): string {
  if (record.settlement === "not_applicable") {
    return record.route === "local" ? t.value.usage.settlement.local : t.value.usage.settlement.not_applicable;
  }
  return t.value.usage.settlement[record.settlement];
}

/** The record's token counts in the reader's digits, or a word when none were reported. */
function tokensLine(record: UsageRecordView): string {
  if (record.prompt_tokens === null || record.completion_tokens === null) return t.value.usage.tokensUnknown;
  return fill(t.value.models.usage, {
    prompt: formatNumber(lang.value, record.prompt_tokens),
    completion: formatNumber(lang.value, record.completion_tokens),
  });
}
</script>

<template>
  <section v-if="!overview && failure && !busy" class="card">
    <p role="alert">{{ t.common.offline }}</p>
    <button type="button" @click="refresh">{{ t.common.retry }}</button>
  </section>
  <p v-else-if="!overview" class="muted">{{ t.common.loading }}</p>
  <template v-else>
    <header class="page-head">
      <h1>{{ t.models.title }}</h1>
      <p class="muted">{{ t.models.intro }}</p>
      <button :disabled="busy" @click="refresh">{{ busy ? t.common.loading : t.common.refresh }}</button>
    </header>

    <section v-if="runtime" class="card">
      <h2>{{ t.models.managedRuntime }}</h2>
      <p class="muted">{{ t.models.managedRuntimeInfo }}</p>
      <p v-if="!runtime.supported" class="warn">{{ t.models.runtimeUnsupported }}</p>
      <template v-else>
        <p class="small">
          {{ fill(t.models.runtimeVersion, {
            version: isolate(runtime.pinned_version ?? ""),
            size: formatNumber(lang, Math.round((runtime.download_size ?? 0) / 1_048_576)),
            ram: formatNumber(lang, runtime.ram_gb),
          }) }}
        </p>
        <p v-if="runtime.state === 'working'" class="muted">{{ t.models.runtimeWorking }}</p>
        <p v-if="runtime.state === 'failed' || runtime.error" role="alert" class="warn small">{{ runtimeErrorText() }}</p>
        <label v-if="!runtime.license_accepted" class="field-row">
          <input type="checkbox" :disabled="runtimeBusy" @change="acceptRuntimeLicense" />
          <span>{{ fill(t.models.runtimeLicense, { name: runtime.license_name ?? "" }) }}</span>
        </label>
        <div class="actions">
          <button
            v-if="runtime.license_accepted && runtime.state !== 'running' && runtime.state !== 'working'"
            :disabled="runtimeBusy"
            @click="setupRuntime"
          >
            {{ runtime.state === 'stopped' ? t.models.runtimeStart : t.models.runtimeSetup }}
          </button>
          <button v-if="runtime.state === 'running'" :disabled="runtimeBusy" @click="stopRuntime">
            {{ t.models.runtimeStop }}
          </button>
          <button v-if="runtime.state === 'running' || runtime.state === 'stopped'" :disabled="runtimeBusy" @click="setupRuntime">
            {{ t.models.runtimeRepair }}
          </button>
          <button v-if="runtime.installed" :disabled="runtimeBusy" @click="removeRuntime">
            {{ t.models.runtimeRemove }}
          </button>
        </div>
        <p v-if="runtimeError && !runtime.error" role="alert" class="warn small">{{ runtimeErrorText() }}</p>

        <h3>{{ t.models.runtimeCatalogue }}</h3>
        <ul class="models">
          <li v-for="offer in runtime.offers" :key="offer.name">
            <strong dir="ltr">{{ offer.name }}</strong>
            <span class="muted small">{{ fill(t.models.runtimeOfferSize, { size: formatNumber(lang, offer.size_gb), ram: formatNumber(lang, offer.min_ram_gb) }) }}</span>
            <span v-if="!offer.fits" class="warn small">{{ fill(t.models.runtimeNeedsRam, { ram: formatNumber(lang, offer.min_ram_gb) }) }}</span>
            <span v-if="offer.installed" class="muted small">{{ t.models.runtimeInstalled }}</span>
            <label v-if="!offer.accepted" class="field-row">
              <input type="checkbox" :disabled="runtimeBusy" @change="acceptOfferLicense(offer.name, $event)" />
              <span class="small">{{ fill(t.models.runtimeOfferLicense, { name: offer.license }) }}</span>
            </label>
            <button
              v-if="!offer.installed"
              :disabled="runtimeBusy || !offer.fits || !offer.accepted || runtime.state !== 'running'"
              @click="pullModel(offer.name)"
            >
              {{ t.models.runtimePull }}
            </button>
            <template v-else>
              <button v-if="pendingPrune !== offer.name" :disabled="runtimeBusy" @click="pendingPrune = offer.name">
                {{ t.models.runtimePrune }}
              </button>
              <button v-else :disabled="runtimeBusy" @click="pruneModel(offer.name)">
                {{ t.models.runtimePruneConfirm }}
              </button>
            </template>
          </li>
        </ul>
      </template>
    </section>

    <section class="card">
      <h2>{{ t.models.local }}</h2>
      <p class="muted">{{ t.models.localFree }}</p>
      <p class="small" dir="ltr">{{ fill(t.models.localUrl, { url: overview.local.url }) }}</p>
      <p v-if="overview.local.running === false" class="warn">{{ t.models.localNotRunning }}</p>
      <p v-if="overview.local.running" class="ok">
        {{ fill(t.models.localRunning, { version: overview.local.version ?? t.common.unknown }) }}
      </p>
      <p v-if="overview.local.running && localModels.length === 0" class="muted">{{ t.models.localNoModels }}</p>
      <ul class="models">
        <li v-for="m in localModels" :key="m.name">
          <strong dir="ltr">{{ m.name }}</strong>
          <span class="muted small" dir="ltr">{{ [m.parameter_size, m.quantization].filter(Boolean).join(" · ") }}</span>
        </li>
        <li v-for="m in remoteListed" :key="m.name" class="muted">
          <span dir="ltr">{{ m.name }}</span> — <span class="small">{{ t.models.remoteListed }}</span>
        </li>
      </ul>
    </section>

    <section class="card">
      <h2>{{ t.models.cloud }}</h2>
      <p class="muted">{{ t.models.cloudInfo }}</p>
      <AvailabilityLine :availability="overview.routes.time_pass" />
      <RemoteList :models="cloudModels" />
    </section>

    <section class="card">
      <h2>{{ t.models.providers }}</h2>
      <p class="muted">{{ t.models.providersInfo }}</p>
      <AvailabilityLine :availability="overview.routes.metered" />
      <RemoteList :models="providerModels" />
    </section>

    <section class="card">
      <h2>{{ t.models.tryIt }}</h2>
      <select v-model="target" :aria-label="t.models.pick">
        <option value="">{{ t.models.pick }}</option>
        <option v-for="x in targets" :key="x.key" :value="x.key">{{ x.label }}</option>
      </select>
      <label class="field wide">
        <span>{{ t.models.promptLabel }}</span>
        <textarea v-model="prompt" :rows="3" :placeholder="t.models.promptPlaceholder" dir="auto" />
      </label>
      <div class="actions">
        <button :disabled="running || !target || !prompt.trim()" @click="send">{{ t.common.send }}</button>
        <button :disabled="!running" @click="stop">{{ t.common.cancel }}</button>
      </div>
      <SpendingNotice
        v-if="blocked"
        :quote="blocked"
        :local-available="!!localTarget"
        :busy="spendingBusy"
        @local="useLocalForBlocked"
        @raise="raiseForBlocked"
        @cancel="blocked = null"
      />
      <p v-for="(line, index) in toolLines" :key="index" class="muted small tool-used">{{ line }}</p>
      <pre v-if="answer" class="answer" dir="auto">{{ answer }}</pre>
      <p v-if="usageLine" class="muted small">{{ usageLine }}</p>
      <p v-if="failureMessage" role="alert" class="warn">{{ failureMessage }}</p>
    </section>

    <section class="card">
      <h2>{{ t.usage.title }}</h2>
      <p v-if="recent.length === 0" class="muted">{{ t.usage.empty }}</p>
      <ul v-else class="models usage-list">
        <li v-for="record in recent" :key="record.id">
          <strong dir="ltr">{{ record.served_model ?? record.requested_model }}</strong>
          <span class="muted small">{{ t.usage.requestStates[record.request_state] }}</span>
          <span class="muted small">{{ settlementWords(record) }}</span>
          <span class="muted small">{{ tokensLine(record) }}</span>
        </li>
      </ul>
    </section>
  </template>
</template>
