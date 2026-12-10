<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { api, errorCode, type AccountOverview } from "~/lib/api";
import { fill, formatCents, formatDate, formatDuration, formatMicroUsd, formatNumber, formatPercent } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

const { lang, t } = useI18n();

const view = ref<AccountOverview | null>(null);
const amount = ref("");
const error = ref<string | null>(null);
const busy = ref(false);

function load(): void {
  api
    .accountOverview()
    .then((value) => {
      view.value = value;
    })
    .catch(() => {
      error.value = "internal";
    });
}

// While a payment page may be open, read its outcome every few seconds. A new view
// replaces the timer, and unmounting stops it, as the React effect's cleanup did.
let pollTimer: number | undefined;

function stopPolling(): void {
  if (pollTimer !== undefined) {
    window.clearInterval(pollTimer);
    pollTimer = undefined;
  }
}

watch(view, (current) => {
  stopPolling();
  const open = current?.attempts.filter((a) => a.state === "awaiting_payment") ?? [];
  if (open.length === 0) return;
  pollTimer = window.setInterval(() => {
    Promise.allSettled(open.map((a) => api.pollPurchase(a.id))).then(load);
  }, 5000);
});

onMounted(() => {
  load();
  api
    .accountRefresh()
    .then((value) => {
      view.value = value;
    })
    .catch(() => {});
});

onUnmounted(stopPolling);

const paymentsReady = computed(() => view.value?.payments.state === "configured");
const canBuy = computed(() => !!view.value?.signed_in && paymentsReady.value && !busy.value);

/** The sentence for a known invalid reason; the raw reason code never reaches the person. */
const paymentsInvalidDetail = computed(() => {
  const payments = view.value?.payments;
  if (payments?.state !== "invalid") return null;
  return t.value.settings.setupReason[payments.reason] ?? null;
});

const age = computed(() => {
  const seen = view.value?.entitlements.age_secs;
  if (seen === null || seen === undefined) return null;
  return seen < 120
    ? fill(t.value.common.secondsAgo, { n: formatNumber(lang.value, Math.round(seen)) })
    : fill(t.value.common.minutesAgo, { n: formatNumber(lang.value, Math.round(seen / 60)) });
});

const passLine = computed(() => {
  const entitlements = view.value?.entitlements;
  if (!entitlements) return "";
  if (entitlements.time_pass.state === "active" && entitlements.pass_seconds_left !== null) {
    return fill(t.value.account.passActive, {
      left: formatDuration(lang.value, entitlements.pass_seconds_left),
    });
  }
  return entitlements.time_pass.state === "unknown" ? t.value.account.passUnknown : t.value.account.passInactive;
});

// OQ-10: the share used and the reset date, in the reader's calendar; never the dollars.
const allowanceLine = computed(() => {
  const allowance = view.value?.entitlements.allowance;
  if (!allowance) return null;
  const used = fill(t.value.account.allowanceUsed, { percent: formatPercent(lang.value, allowance.share_used_percent / 100) });
  const resets = fill(t.value.account.allowanceResets, { date: formatDate(lang.value, allowance.resets_at) });
  return `${used} · ${resets}`;
});

const balanceLine = computed(() => {
  const credits = view.value?.entitlements.credits;
  return credits?.state === "balance"
    ? fill(t.value.account.balance, { amount: formatMicroUsd(lang.value, credits.remaining) })
    : t.value.account.balanceUnknown;
});

function refreshAccount(): void {
  api
    .accountRefresh()
    .then((value) => {
      view.value = value;
    })
    .catch((err) => {
      error.value = errorCode(err);
    });
}

function runPurchase(run: () => Promise<unknown>): void {
  busy.value = true;
  error.value = null;
  run()
    .then(load)
    .catch((err) => {
      error.value = errorCode(err);
    })
    .finally(() => {
      busy.value = false;
    });
}
</script>

<template>
  <p v-if="!view">{{ t.common.loading }}</p>
  <template v-else>
    <header class="page-head">
      <h1>{{ t.account.title }}</h1>
      <p v-if="view.signed_in" class="muted" dir="auto">{{ fill(t.account.signedInAs, { id: view.account_id ?? "" }) }}</p>
      <p v-else class="warn">{{ t.account.notSignedIn }}</p>
      <p v-if="view.payments.state === 'not_configured'" class="muted">{{ t.account.paymentsNotReady }}</p>
      <p v-if="view.payments.state === 'invalid'" class="warn">{{ t.account.paymentsInvalid }}</p>
      <p v-if="paymentsInvalidDetail" class="warn small">{{ paymentsInvalidDetail }}</p>
      <button @click="refreshAccount">{{ t.common.refresh }}</button>
    </header>

    <section class="card">
      <h2>{{ t.account.pass }}</h2>
      <p>
        {{ passLine }}
        <span v-if="age" class="muted small"> · {{ fill(t.common.asOf, { age }) }}</span>
      </p>
      <p v-if="allowanceLine" class="muted small">{{ allowanceLine }}</p>
      <h3>{{ t.account.plans }}</h3>
      <div class="plans">
        <div v-for="p in view.plans" :key="p.key" class="plan">
          <div>
            {{ p.months === 1 ? t.account.planLabelOne : fill(t.account.planLabel, { months: formatNumber(lang, p.months) }) }}
          </div>
          <div v-if="p.state === 'offered'" class="price">{{ formatCents(lang, p.amount_cents) }}</div>
          <button :disabled="!canBuy || p.state !== 'offered'" @click="runPurchase(() => api.buyPlan(p.key))">
            {{ p.state === 'offered' || !paymentsReady ? t.account.buy : t.account.notOffered }}
          </button>
        </div>
      </div>
    </section>

    <section class="card">
      <h2>{{ t.account.credit }}</h2>
      <p>{{ balanceLine }}</p>
      <form class="inline" @submit.prevent="runPurchase(() => api.topUp(amount))">
        <input v-model="amount" inputmode="decimal" :placeholder="t.account.topUpPlaceholder" dir="ltr" />
        <button type="submit" :disabled="!canBuy || !view.top_up.offered || !amount.trim()">
          {{ view.top_up.offered || !paymentsReady ? t.account.topUp : t.account.notOffered }}
        </button>
      </form>
      <p class="muted small">
        {{
          fill(t.account.topUpHint, {
            min: formatCents(lang, view.top_up.min_cents),
            max: formatCents(lang, view.top_up.max_cents),
          })
        }}
      </p>
    </section>

    <p class="muted small">{{ t.account.independent }}</p>
    <p v-if="error" role="alert" class="warn">{{ t.errors[error] ?? t.errors.internal }}</p>

    <section v-if="view.attempts.length > 0" class="card">
      <h2>{{ t.account.purchases }}</h2>
      <ul class="attempts">
        <AttemptRow v-for="a in view.attempts" :key="a.id" :attempt="a" @change="load" />
      </ul>
    </section>
  </template>
</template>
