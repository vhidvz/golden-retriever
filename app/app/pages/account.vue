<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import {
  api,
  errorCode,
  type AccountOverview,
  type ActivityEntry,
  type ActivityKind,
  type ActivityRoute,
  type Plan,
  type SpendingPeriod,
  type SpendingStateView,
} from "~/lib/api";
import { fill, formatAmount, formatCents, formatDate, formatDuration, formatMicroUsd, formatNumber, formatPercent } from "~/lib/i18n";
import { useI18n } from "~/composables/useI18n";

const { lang, t } = useI18n();

const view = ref<AccountOverview | null>(null);
const amount = ref("");
const error = ref<string | null>(null);
const busy = ref(false);
// A sign-in waits for the person in the system browser; this shows its Cancel while it does.
const signingIn = ref(false);

// Pocket money (D-068): the local courtesy ceiling for paid models.
const spending = ref<SpendingStateView | null>(null);
const spendingAmount = ref("");
const spendingPeriod = ref<SpendingPeriod>("weekly");
const spendingError = ref<string | null>(null);
const spendingBusy = ref(false);
const spendingSaved = ref(false);
const spendingTouched = ref(false);

// The activity list (T2.3). Its pages arrive from the server; a failed read is "unknown",
// never "empty", and a failed "load more" keeps the rows already shown.
const activity = ref<ActivityEntry[]>([]);
const activityState = ref<"idle" | "loading" | "known" | "unknown">("idle");
const activityAge = ref<number | null>(null);
// The wall-clock instant the stored age belongs to. A later IPC failure advances the age by
// the time since, instead of showing the age the last successful read had when it arrived.
let activityAgeAt: number | null = null;
const activityCursor = ref<string | null>(null);
const activityBusy = ref(false);
const activityMoreFailed = ref(false);
// The newest activity read's ticket: a response from an older read is stale and ignored, so a
// refresh racing a load-more cannot append to, or overwrite, the wrong list.
let activityRequest = 0;
// The same guard for the account snapshot: a read started before a sign-in or sign-out must
// not overwrite the session that replaced it.
let overviewRequest = 0;

/** Takes an overview as the page's snapshot and starts the activity read once, from either
 *  the overview or the refresh path. Only a signed-in person has server activity. */
function adopt(value: AccountOverview): void {
  view.value = value;
  if (value.signed_in && activityState.value === "idle") loadActivity(null);
}

function load(): void {
  const request = ++overviewRequest;
  api
    .accountOverview()
    .then((value) => {
      if (request === overviewRequest) adopt(value);
    })
    .catch(() => {
      if (request === overviewRequest) error.value = "internal";
    });
}

/**
 * The first read: what this computer knows at once, and the server's word over it when it comes.
 * Without the server the page still opens; only when neither answers is there nothing to show.
 */
function open(): void {
  const request = ++overviewRequest;
  error.value = null;
  let refreshed = false;
  const known = api.accountOverview().then((value) => {
    if (request === overviewRequest && !refreshed) adopt(value);
  });
  const fresh = api.accountRefresh().then((value) => {
    refreshed = true;
    if (request === overviewRequest) adopt(value);
  });
  void Promise.allSettled([known, fresh]).then(() => {
    if (request === overviewRequest && view.value === null) error.value = "internal";
  });
}

/** Reads one page. A failed first page wipes the list to "unknown"; a failed older page
 *  keeps what was read and offers another try. */
function loadActivity(cursor: string | null): void {
  const first = cursor === null;
  const request = ++activityRequest;
  if (first) {
    activityState.value = "loading";
    activityMoreFailed.value = false;
  }
  activityBusy.value = true;
  api
    .accountActivity(cursor)
    .then((page) => {
      if (request !== activityRequest) return;
      if (page.state === "unknown") {
        if (first) {
          activity.value = [];
          activityCursor.value = null;
          activityState.value = "unknown";
          recordAge(page.age_secs);
        } else {
          activityMoreFailed.value = true;
        }
        return;
      }
      activity.value = first ? page.entries : activity.value.concat(page.entries);
      recordAge(page.age_secs);
      activityCursor.value = page.next_cursor;
      activityState.value = "known";
      activityMoreFailed.value = false;
    })
    .catch(() => {
      if (request !== activityRequest) return;
      if (first) {
        activity.value = [];
        activityCursor.value = null;
        activityState.value = "unknown";
        // An IPC failure says nothing new about when the last read succeeded, but the age has
        // grown since it was received: advance it, never below zero if the wall clock stepped
        // back (NTP, a manual change or a time-zone shift). With no successful read there is
        // no age to advance.
        if (activityAge.value !== null && activityAgeAt !== null) {
          activityAge.value = Math.max(0, activityAge.value + (Date.now() - activityAgeAt) / 1000);
          activityAgeAt = Date.now();
        }
      } else {
        activityMoreFailed.value = true;
      }
    })
    .finally(() => {
      if (request === activityRequest) activityBusy.value = false;
    });
}

/** Stores the last read's age with the instant it belongs to, so a later failure can age it. */
function recordAge(seconds: number | null): void {
  activityAge.value = seconds;
  activityAgeAt = seconds === null ? null : Date.now();
}

function activityKindWord(kind: ActivityKind): string {
  return t.value.account.activityKinds[kind] ?? t.value.account.activityKinds.other;
}

function activityRouteWord(route: ActivityRoute | null): string {
  return route ? t.value.account.activityRoutes[route] : "";
}

function ageWords(seconds: number): string {
  return seconds < 120
    ? fill(t.value.common.secondsAgo, { n: formatNumber(lang.value, Math.round(seconds)) })
    : fill(t.value.common.minutesAgo, { n: formatNumber(lang.value, Math.round(seconds / 60)) });
}

const activityAgeText = computed(() => (activityAge.value === null ? null : ageWords(activityAge.value)));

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

/** The ceiling as the person would type it, in their own digits; the shell reads both. */
function ceilingText(value: SpendingStateView): string {
  return value.limit_micro === null ? "" : formatAmount(lang.value, value.limit_micro);
}

// The saved language can arrive after the ceiling did.
watch(lang, () => {
  if (spending.value && !spendingTouched.value) spendingAmount.value = ceilingText(spending.value);
});

function loadSpending(): void {
  api
    .spendingState()
    .then((value) => {
      spending.value = value;
      spendingPeriod.value = value.period;
      if (!spendingTouched.value) {
        spendingAmount.value = ceilingText(value);
      }
    })
    .catch(() => {
      spendingError.value = "internal";
    });
}

function saveSpending(off = false): void {
  if (spendingBusy.value) return;
  spendingBusy.value = true;
  spendingError.value = null;
  spendingSaved.value = false;
  api
    .spendingSetCeiling(off ? null : spendingAmount.value, spendingPeriod.value)
    .then((value) => {
      spending.value = value;
      spendingPeriod.value = value.period;
      spendingAmount.value = ceilingText(value);
      spendingTouched.value = false;
      spendingSaved.value = true;
    })
    .catch((err) => {
      spendingError.value = errorCode(err);
    })
    .finally(() => {
      spendingBusy.value = false;
    });
}

const spendingSpentLine = computed(() => {
  const current = spending.value;
  if (!current) return "";
  if (!current.spend_known) return t.value.spending.spendUnknown;
  const spent = formatMicroUsd(lang.value, current.spent_micro);
  const base = fill(t.value.spending.spent[current.period], { spent });
  return current.limit_micro === null
    ? base
    : `${base} ${fill(t.value.spending.ofLimit, { limit: formatMicroUsd(lang.value, current.limit_micro) })}`;
});

const spendingErrorText = computed(() => {
  const code = spendingError.value;
  if (!code) return null;
  return t.value.errors[code] ?? t.value.errors.internal;
});

onMounted(() => {
  open();
  loadSpending();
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
  return seen === null || seen === undefined ? null : ageWords(seen);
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

/** SC-13: a refund or dispute can leave the balance below zero, a debt rather than a zero. */
const balanceNegative = computed(() => {
  const credits = view.value?.entitlements.credits;
  return credits?.state === "balance" && credits.remaining < 0;
});

/**
 * The Buy button's words. SC-65: a plan a route does not sell because its sales are off
 * (an inactive or missing price) reads "not offered yet"; any other reason — a changed
 * amount, another currency, an unreadable catalogue — keeps the plain "not offered".
 */
function planActionWord(plan: Plan): string {
  if (plan.state === "offered" || !paymentsReady.value) return t.value.account.buy;
  return plan.reason === "inactive" || plan.reason === "no_price"
    ? t.value.account.notOfferedYet
    : t.value.account.notOffered;
}

function refreshAccount(): void {
  loadSpending();
  const request = ++overviewRequest;
  api
    .accountRefresh()
    .then((value) => {
      if (request !== overviewRequest) return;
      view.value = value;
      if (value.signed_in) loadActivity(null);
    })
    .catch((err) => {
      if (request === overviewRequest) error.value = errorCode(err);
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

/**
 * Takes the account the shell answers after sign-in or sign-out. The activity list belongs to
 * the session, so a change starts it again (signed in) or drops it (signed out), and a late
 * answer from the previous session is ignored.
 */
function adoptSession(value: AccountOverview): void {
  view.value = value;
  activity.value = [];
  activityCursor.value = null;
  activityMoreFailed.value = false;
  activityRequest++;
  if (value.signed_in) {
    activityState.value = "loading";
    loadActivity(null);
  } else {
    activityState.value = "idle";
    activityAge.value = null;
    activityAgeAt = null;
  }
}

/**
 * Sign-in opens the system browser; the shell answers once the callback has been handled. A
 * purchase poll or an overview read started under the old session must not land afterwards,
 * so polling stops and the read ticket advances before the call.
 */
function runSession(run: () => Promise<AccountOverview>, isSignIn = false): void {
  busy.value = true;
  error.value = null;
  stopPolling();
  const request = ++overviewRequest;
  run()
    .then((value) => {
      if (request === overviewRequest) adoptSession(value);
    })
    .catch((err) => {
      if (request === overviewRequest) error.value = errorCode(err);
    })
    .finally(() => {
      busy.value = false;
      if (isSignIn) signingIn.value = false;
    });
}

function signIn(): void {
  signingIn.value = true;
  runSession(() => api.signIn(), true);
}

/** Stops waiting for the browser; the shell closes the listener and the attempt interrupts. */
function cancelSignIn(): void {
  api.cancelSignIn().catch(() => {});
}

function signOut(): void {
  runSession(() => api.signOut());
}
</script>

<template>
  <section v-if="!view && error" class="card">
    <p role="alert">{{ t.common.offline }}</p>
    <button type="button" @click="open">{{ t.common.retry }}</button>
  </section>
  <p v-else-if="!view" class="muted">{{ t.common.loading }}</p>
  <template v-else>
    <header class="page-head">
      <h1>{{ t.account.title }}</h1>
      <template v-if="view.signed_in">
        <p class="muted" dir="auto">{{ fill(t.account.signedInAs, { id: view.account_id ?? "" }) }}</p>
        <p v-if="view.developer_session" class="muted small">{{ t.account.developerSession }}</p>
        <button v-if="!view.developer_session" :disabled="busy" @click="signOut">{{ t.account.signOut }}</button>
      </template>
      <template v-else>
        <p class="warn">{{ t.account.notSignedIn }}</p>
        <p v-if="view.identity.state === 'not_configured'" class="muted">{{ t.account.identityNotSetUp }}</p>
        <p v-else-if="view.identity.state === 'invalid'" class="warn">{{ t.account.identityInvalid }}</p>
        <button v-else-if="!view.developer_session" :disabled="busy" @click="signIn">{{ t.account.signIn }}</button>
        <button v-if="signingIn" @click="cancelSignIn">{{ t.account.cancelSignIn }}</button>
      </template>
      <!-- SC-62: shown signed in or with a stored session that launch could not resume. -->
      <p v-if="view.sign_in_unreachable" class="warn">{{ t.account.signInUnreachable }}</p>
      <!-- D-015's note is about the credential store; a developer override has none. -->
      <p v-if="!view.developer_session" class="muted small">{{ t.account.sessionNote }}</p>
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
            {{ planActionWord(p) }}
          </button>
        </div>
      </div>
    </section>

    <section class="card">
      <h2>{{ t.account.credit }}</h2>
      <p>{{ balanceLine }}</p>
      <p v-if="balanceNegative" class="warn small">{{ t.account.balanceNegative }}</p>
      <form class="field-row" @submit.prevent="runPurchase(() => api.topUp(amount))">
        <label class="field">
          <span>{{ t.account.topUpLabel }}</span>
          <input v-model="amount" inputmode="decimal" dir="ltr" />
        </label>
        <button type="submit" :disabled="!canBuy || !view.top_up.offered || !amount.trim()">
          {{ view.top_up.offered || !paymentsReady ? t.account.topUp : t.account.notOfferedYet }}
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

    <section class="card spending-card">
      <h2>{{ t.spending.title }}</h2>
      <p class="muted small">{{ t.spending.intro }}</p>
      <template v-if="spending">
        <p>{{ spendingSpentLine }}</p>
        <p class="muted small">{{ fill(t.spending.resets, { date: formatDate(lang, spending.resets_at) }) }}</p>
        <p v-if="spending.limit_micro === null" class="muted">{{ t.spending.noCeiling }}</p>
        <p v-if="spending.unknown_count > 0" class="muted small">{{ t.spending.unknown }}</p>
        <form class="field-row" @submit.prevent="saveSpending(false)">
          <select v-model="spendingPeriod" :aria-label="t.spending.period">
            <option value="weekly">{{ t.spending.weekly }}</option>
            <option value="monthly">{{ t.spending.monthly }}</option>
          </select>
          <label class="field">
            <span>{{ t.spending.amountLabel }}</span>
            <input v-model="spendingAmount" inputmode="decimal" dir="ltr" @input="spendingTouched = true; spendingSaved = false" />
          </label>
          <button type="submit" :disabled="spendingBusy">{{ t.spending.save }}</button>
          <button v-if="spending.limit_micro !== null" type="button" class="link" :disabled="spendingBusy" @click="saveSpending(true)">
            {{ t.spending.off }}
          </button>
        </form>
        <p v-if="spendingSaved" class="ok small">{{ t.spending.saved }}</p>
        <p class="muted small">{{ t.spending.courtesy }}</p>
      </template>
      <p v-if="spendingErrorText" role="alert" class="warn">{{ spendingErrorText }}</p>
      <p v-else-if="!spending" class="muted">{{ t.common.loading }}</p>
    </section>

    <section v-if="view.signed_in" class="card activity-card">
      <h2>{{ t.account.activity }}</h2>
      <p v-if="activityState === 'loading' || activityState === 'idle'" class="muted">{{ t.common.loading }}</p>
      <p v-else-if="activityState === 'unknown'">
        {{ t.account.activityUnknown
        }}<span v-if="activityAgeText" class="muted small"> · {{ fill(t.common.asOf, { age: activityAgeText }) }}</span>
      </p>
      <p v-else-if="activity.length === 0" class="muted">{{ t.account.activityEmpty }}</p>
      <template v-else>
        <ul class="activity">
          <li v-for="entry in activity" :key="entry.id">
            <span class="when">{{ formatDate(lang, entry.at) }}</span>
            <span class="kind">{{ activityKindWord(entry.kind) }}</span>
            <span v-if="entry.route" class="muted small">{{ activityRouteWord(entry.route) }}</span>
            <span v-if="entry.cause" class="muted small">{{ fill(t.account.activityReference, { ref: entry.cause }) }}</span>
            <span class="amount">{{ formatMicroUsd(lang, entry.amount_micro_usd) }}</span>
          </li>
        </ul>
        <button v-if="activityCursor" :disabled="activityBusy" @click="loadActivity(activityCursor)">
          {{ t.account.activityLoadMore }}
        </button>
        <p v-if="activityMoreFailed" class="warn small">{{ t.account.activityLoadFailed }}</p>
      </template>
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
