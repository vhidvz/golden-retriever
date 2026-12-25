<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref } from "vue";
import {
  api,
  errorCode,
  type Attempt,
  type HabitAnswerView,
  type HelperPreview,
  type HelperView,
  type MarketplaceApplication,
  type MarketplaceEarnings,
  type MarketplaceEntitlement,
  type MarketplaceListing,
  type MarketplacePayout,
  type MarketplaceLocalizedText,
  type MarketplacePrepared,
  type MarketplacePublisherVersion,
  type MarketplaceRow,
  type MarketplaceRunOutcome,
  type MarketplaceRunPlan,
  type MarketplaceRunResult,
  type MarketplaceStateView,
  type PrivateSkill,
  type SkillOutcome,
  type SkillPolicy,
  type SkillResult,
  type SkillsState,
  type SkillView,
} from "~/lib/api";
import { fill, isolate, formatAmount, formatDate, formatNumber } from "~/lib/i18n";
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

// The marketplace shelf. Its catalog is public; entitlements need a session. Unknown stays
// unknown, never free, and nothing here carries a plaintext skill body.
const marketplace = ref<MarketplaceStateView | null>(null);
const marketplaceLoading = ref(true);
const marketplaceCatalogTried = ref(false);
const marketplaceError = ref<string | null>(null);
const marketplaceActionError = ref<string | null>(null);
const marketplaceRows = ref<MarketplaceRow[]>([]);
const entitlements = ref<MarketplaceEntitlement[]>([]);
const entitlementsLoaded = ref(false);
const grantedLocally = ref<Record<string, boolean>>({});
// The last server-granted version seen per listing. A later successful read that no longer
// grants the listing reads as revoked/refunded, never as free; a failed read stays unknown.
const knownGranted = ref<Record<string, number>>({});
// Paid skill checkout attempts, shown and resumed per listing. The attempt store is the
// shell's persisted one; the page never decides access from an attempt state.
const skillAttempts = ref<Record<string, Attempt>>({});
const buying = ref<string | null>(null);
const checking = ref<string | null>(null);
const purchaseErrors = ref<Record<string, string>>({});
const selectedListing = ref<MarketplaceListing | null>(null);
const detailLoading = ref<string | null>(null);
const detailError = ref<string | null>(null);
const granting = ref<string | null>(null);
// Explicit Prepare action state per listing/version. The prepare view holds verified encrypted
// metadata only; no plaintext, body preview or key material is ever stored or shown here.
const prepared = ref<Record<string, MarketplacePrepared>>({});
const preparingKey = ref<string | null>(null);
const prepareErrors = ref<Record<string, string>>({});

// The explicit Run form for a verified prepared artifact. It holds only action metadata and
// values the person types for this run; nothing is prefilled from disk or persisted.
type RunApproval = Extract<MarketplaceRunOutcome, { state: "needs_approval" }>;
interface MarketplaceRunForm {
  listing_id: string;
  version: number;
  plan: MarketplaceRunPlan;
  actionId: string;
  values: Record<string, string>;
  busy: boolean;
  stopping: boolean;
  approval: RunApproval | null;
  result: MarketplaceRunResult | null;
  error: string | null;
}
const runForms = ref<Record<string, MarketplaceRunForm>>({});
const runLoading = ref<string | null>(null);
const runErrors = ref<Record<string, string>>({});

// Publication requests and creator earnings. The server owns review, KYC and the figures; the
// page shows its answers untouched and never invents a reason, age, split or balance.
const applications = ref<MarketplaceApplication[]>([]);
const applicationsLoaded = ref(false);
const applicationsError = ref<string | null>(null);
const earnings = ref<MarketplaceEarnings | null>(null);
const earningsLoaded = ref(false);
const earningsError = ref<string | null>(null);
const publishing = ref<number | null>(null);
const publishBusy = ref(false);
const publishError = ref<string | null>(null);
const publishSubmitted = ref<string | null>(null);
const publishForm = reactive({
  display_name: "",
  title: "",
  description: "",
  pricing: "paid" as "free" | "paid",
  priceMin: "",
  priceMax: "",
  terms: false,
});
// A later edit is a new version request; the published version stays immutable. The private
// copy stays here and is sent only as the marketplace's protected copy.
const publisherVersions = ref<Record<string, MarketplacePublisherVersion[]>>({});
const versioning = ref<number | null>(null);
const versionBusy = ref(false);
const versionError = ref<string | null>(null);
const versionSubmitted = ref<MarketplacePublisherVersion | null>(null);
const versionForm = reactive({ changelog: "", min_buddy_version: "" });

const marketplaceInvalidReason = computed(() => {
  const reason = marketplace.value?.reason ?? "";
  return t.value.skills.marketplace.invalidReasons[reason] ?? t.value.skills.marketplace.invalidReasonUnknown;
});

const privateSkills = computed(() => state.value?.private_skills ?? []);
const skillForm = reactive({ id: null as number | null, title: "", description: "", body: "" });
const deletingSkill = ref<number | null>(null);
const skillFormReady = computed(() => skillForm.title.trim().length > 0 && skillForm.body.trim().length > 0);
const publishingSkill = computed(() => privateSkills.value.find((skill) => skill.id === publishing.value) ?? null);
const versioningSkill = computed(() => privateSkills.value.find((skill) => skill.id === versioning.value) ?? null);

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

function marketplaceErrorText(code: string): string {
  const normalized = code === "artifact_invalid" ? "skill_invalid" : code;
  return t.value.skills.marketplace.errors[normalized] ?? errorText(code);
}

function actionErrorText(code: string): string {
  return code === "grant_failed" ? t.value.skills.marketplace.grantFailed : marketplaceErrorText(code);
}

function marketplaceKey(row: MarketplaceRow): string {
  return `${row.id}:${row.version}`;
}

function preparedText(): string {
  return t.value.skills.marketplace.prepared;
}

function pickLocalized(text: MarketplaceLocalizedText | null | undefined): string {
  if (!text) return "";
  return lang.value === "fa" ? text.fa : text.en;
}

function runFormKey(row: MarketplaceRow): string {
  return marketplaceKey(row);
}

function selectedRunAction(form: MarketplaceRunForm) {
  return form.plan.actions.find((action) => action.id === form.actionId) ?? form.plan.actions[0] ?? null;
}

function runReady(form: MarketplaceRunForm): boolean {
  const action = selectedRunAction(form);
  if (!action) return false;
  const inputs = action.inputs ?? [];
  if (inputs.length > 0) {
    return inputs.every((input) => {
      const value = form.values[input.id] ?? "";
      if (input.kind === "text" && typeof input.max_chars === "number" && value.length > input.max_chars) return false;
      if (input.kind === "choice" && value !== "" && !(input.values ?? []).includes(value)) return false;
      if (input.required && value.trim().length === 0) return false;
      return true;
    });
  }
  return action.type_text.every((field) => (form.values[String(field.step)] ?? "").trim().length > 0);
}

function runValues(form: MarketplaceRunForm): Record<string, string> {
  const action = selectedRunAction(form);
  const values: Record<string, string> = {};
  const inputs = action?.inputs ?? [];
  if (inputs.length > 0) {
    for (const input of inputs) values[input.id] = form.values[input.id] ?? "";
    return values;
  }
  for (const field of action?.type_text ?? []) {
    values[String(field.step)] = form.values[String(field.step)] ?? "";
  }
  return values;
}

function runActionPermissions(form: MarketplaceRunForm): string[] {
  return selectedRunAction(form)?.permissions ?? [];
}

function runTypeTextFields(form: MarketplaceRunForm) {
  return selectedRunAction(form)?.type_text ?? [];
}

function runInputs(form: MarketplaceRunForm) {
  return selectedRunAction(form)?.inputs ?? [];
}

function runFormsFor(row: MarketplaceRow): MarketplaceRunForm[] {
  const form = runForms.value[marketplaceKey(row)];
  return form ? [form] : [];
}

function runApprovalReasonText(code: string): string {
  return t.value.skills.marketplace.run.reasons[code] ?? marketplaceErrorText(code);
}

function setRunValue(form: MarketplaceRunForm, step: number, event: Event): void {
  form.values = { ...form.values, [String(step)]: (event.target as HTMLInputElement).value };
}

function setRunInputValue(form: MarketplaceRunForm, id: string, event: Event): void {
  form.values = { ...form.values, [id]: (event.target as HTMLInputElement | HTMLSelectElement).value };
}

function selectRunAction(form: MarketplaceRunForm, event: Event): void {
  form.actionId = (event.target as HTMLSelectElement).value;
  form.values = {};
  form.approval = null;
  form.result = null;
  form.error = null;
}

async function openRun(row: MarketplaceRow): Promise<void> {
  const key = runFormKey(row);
  if (runLoading.value) return;
  if (runForms.value[key]) {
    await closeRun(key);
    return;
  }
  runLoading.value = key;
  const nextErrors = { ...runErrors.value };
  delete nextErrors[key];
  runErrors.value = nextErrors;
  try {
    const plan = await api.marketplaceRunPlan(row.id, row.version);
    const first = plan.actions.find((action) => action.id === plan.entry) ?? plan.actions[0];
    runForms.value = {
      ...runForms.value,
      [key]: {
        listing_id: row.id,
        version: row.version,
        plan,
        actionId: first?.id ?? "",
        values: {},
        busy: false,
        stopping: false,
        approval: null,
        result: null,
        error: null,
      },
    };
  } catch (e) {
    const code = errorCode(e);
    if ((code === "not_signed_in" || code === "unauthorized") && marketplace.value) {
      marketplace.value = { ...marketplace.value, signed_in: false, state: "signed_out" };
    }
    if (code === "entitlement_required") await refreshEntitlements();
    runErrors.value = { ...runErrors.value, [key]: code };
  } finally {
    runLoading.value = null;
  }
}

async function closeRun(key: string): Promise<void> {
  const form = runForms.value[key];
  if (form?.approval) {
    try {
      await api.skillApprovalRevoke("marketplace_run", form.approval.arguments);
    } catch {
      // The approval expires on its own; hiding the form is still the person's answer.
    }
  }
  const next = { ...runForms.value };
  delete next[key];
  runForms.value = next;
}

async function cancelRunApproval(form: MarketplaceRunForm): Promise<void> {
  const approval = form.approval;
  if (!approval) return;
  try {
    await api.skillApprovalRevoke("marketplace_run", approval.arguments);
    form.approval = null;
  } catch (e) {
    form.error = errorCode(e);
  }
}

async function runMarketplace(form: MarketplaceRunForm): Promise<void> {
  if (form.busy || !runReady(form)) return;
  form.busy = true;
  form.stopping = false;
  form.error = null;
  form.result = null;
  try {
    const outcome = await api.marketplaceRun(form.listing_id, form.version, form.actionId, runValues(form), false);
    if (outcome.state === "needs_approval") {
      form.approval = outcome;
    } else {
      form.approval = null;
      form.result = outcome.result;
      form.values = {};
    }
  } catch (e) {
    const code = errorCode(e);
    if ((code === "not_signed_in" || code === "unauthorized") && marketplace.value) {
      marketplace.value = { ...marketplace.value, signed_in: false, state: "signed_out" };
    }
    if (code === "entitlement_required") await refreshEntitlements();
    form.error = code;
  } finally {
    form.busy = false;
    form.stopping = false;
  }
}

async function stopMarketplace(form: MarketplaceRunForm): Promise<void> {
  if (!form.busy || form.stopping) return;
  form.stopping = true;
  try {
    await api.marketplaceRunStop();
  } catch (e) {
    form.stopping = false;
    form.error = errorCode(e);
  }
}

async function confirmMarketplaceRun(form: MarketplaceRunForm): Promise<void> {
  const approval = form.approval;
  if (!approval || form.busy) return;
  form.busy = true;
  form.stopping = false;
  form.error = null;
  try {
    const outcome = await api.marketplaceRun(form.listing_id, form.version, form.actionId, runValues(form), true);
    form.approval = null;
    if (outcome.state === "done") {
      form.result = outcome.result;
      form.values = {};
    }
  } catch (e) {
    const code = errorCode(e);
    form.approval = null;
    form.error = code;
  } finally {
    form.busy = false;
    form.stopping = false;
  }
}

function moneyText(micro: number, currency: string): string {
  const amount = formatAmount(lang.value, micro);
  const code = currency.trim().toUpperCase();
  return code ? `${amount} ${code}` : amount;
}

function priceText(row: { price_micro: number; currency: string }): string {
  return moneyText(row.price_micro, row.currency);
}

/** A private skill's stable publication key on the server. */
function skillIdFor(skill: PrivateSkill): string {
  return `private-skill-${skill.id}`;
}

function applicationForSkill(skill: PrivateSkill): MarketplaceApplication | undefined {
  return applications.value.find((item) => item.skill_id === skillIdFor(skill));
}

function listingForSkill(skill: PrivateSkill): string | null {
  const application = applicationForSkill(skill);
  if (!application || application.status !== "approved") return null;
  return application.listing_id;
}

function latestVersionForSkill(skill: PrivateSkill): MarketplacePublisherVersion | undefined {
  const listing = listingForSkill(skill);
  return listing ? publisherVersions.value[listing]?.[0] : undefined;
}

function versionStatusText(status: string): string {
  return t.value.skills.marketplace.publish.versionStatuses[status] ?? t.value.common.unknown;
}

function versionBadge(skill: PrivateSkill): string | null {
  const latest = latestVersionForSkill(skill);
  if (!latest) return null;
  return fill(t.value.skills.marketplace.publish.versionBadge, {
    n: formatNumber(lang.value, latest.version),
    status: versionStatusText(latest.review_status),
  });
}

function openVersion(skill: PrivateSkill): void {
  versionError.value = null;
  versionSubmitted.value = null;
  if (versioning.value === skill.id) {
    versioning.value = null;
    return;
  }
  versioning.value = skill.id;
  versionForm.changelog = "";
  versionForm.min_buddy_version = "";
}

function cancelVersion(): void {
  versioning.value = null;
  versionError.value = null;
}

async function submitVersion(): Promise<void> {
  const skill = versioningSkill.value;
  const listing = skill ? listingForSkill(skill) : null;
  if (!skill || !listing || versionBusy.value) return;
  versionBusy.value = true;
  versionError.value = null;
  versionSubmitted.value = null;
  try {
    const version = await api.marketplacePublishVersion({
      listing_id: listing,
      skill_id: skillIdFor(skill),
      artifact: skill.body,
      changelog: versionForm.changelog.trim(),
      min_buddy_version: versionForm.min_buddy_version.trim(),
    });
    publisherVersions.value = {
      ...publisherVersions.value,
      [listing]: [version, ...(publisherVersions.value[listing] ?? []).filter((item) => item.id !== version.id)],
    };
    versionSubmitted.value = version;
    versioning.value = null;
  } catch (e) {
    const code = errorCode(e);
    if ((code === "not_signed_in" || code === "unauthorized") && marketplace.value) {
      marketplace.value = { ...marketplace.value, signed_in: false, state: "signed_out" };
    }
    versionError.value = code;
  } finally {
    versionBusy.value = false;
  }
}

function applicationStatusText(status: string): string {
  return t.value.skills.marketplace.publish.statuses[status] ?? t.value.common.unknown;
}

function skillPublishBadge(skill: PrivateSkill): string | null {
  const application = applicationForSkill(skill);
  if (!application) return null;
  if (application.status === "approved") return t.value.skills.marketplace.publish.skillPublished;
  if (application.status === "pending") return t.value.skills.marketplace.publish.skillPending;
  if (application.status === "rejected") return t.value.skills.marketplace.publish.skillRejected;
  return applicationStatusText(application.status);
}

function kycStatusText(status: string): string {
  return t.value.skills.marketplace.kyc[status] ?? t.value.common.unknown;
}

function payoutStatusText(status: string): string {
  return t.value.skills.marketplace.earnings.payoutStatuses[status] ?? t.value.common.unknown;
}

/**
 * Parses a price typed in any supported digits (Latin, Persian or Arabic-Indic), with `.` or
 * the Persian `٫` as decimal mark, into integer micro-EUR. Returns null unless positive.
 */
function parseMicro(raw: string): number | null {
  let text = "";
  for (const ch of raw.trim()) {
    const code = ch.codePointAt(0)!;
    if (code >= 0x06f0 && code <= 0x06f9) text += String(code - 0x06f0);
    else if (code >= 0x0660 && code <= 0x0669) text += String(code - 0x0660);
    else if (ch === "٫") text += ".";
    else text += ch;
  }
  text = text.replace(/[,\s٬]/g, "");
  if (!/^\d+(\.\d{1,6})?$/.test(text)) return null;
  const [whole, fraction = ""] = text.split(".");
  const micro = Number(whole) * 1_000_000 + Number((fraction + "000000").slice(0, 6));
  if (!Number.isSafeInteger(micro) || micro <= 0) return null;
  return micro;
}

const publishPriceMin = computed(() => parseMicro(publishForm.priceMin));
const publishPriceMax = computed(() => {
  if (!publishForm.priceMax.trim()) return publishPriceMin.value;
  return parseMicro(publishForm.priceMax);
});
const publishPriceError = computed(() => {
  if (publishForm.pricing !== "paid" || !publishForm.priceMin.trim()) return "";
  if (publishPriceMin.value === null) return t.value.skills.marketplace.publish.invalidPrice;
  if (publishForm.priceMax.trim() && publishPriceMax.value === null) return t.value.skills.marketplace.publish.invalidPrice;
  if (publishPriceMin.value !== null && publishPriceMax.value !== null && publishPriceMin.value > publishPriceMax.value) {
    return t.value.skills.marketplace.publish.invalidPrice;
  }
  return "";
});
const publishReady = computed(
  () =>
    publishForm.display_name.trim().length > 0 &&
    publishForm.title.trim().length > 0 &&
    publishForm.description.trim().length > 0 &&
    publishForm.terms &&
    (publishForm.pricing === "free" ||
      (publishPriceMin.value !== null && publishPriceMax.value !== null && publishPriceMin.value <= publishPriceMax.value)),
);

function priceRangeText(minMicro: number, maxMicro: number | null | undefined, currency: string): string {
  const max = maxMicro ?? minMicro;
  if (max === minMicro) return moneyText(minMicro, currency);
  return fill(t.value.skills.marketplace.publish.priceRange, {
    min: moneyText(minMicro, currency),
    max: moneyText(max, currency),
  });
}

function approvedPriceText(application: MarketplaceApplication): string {
  if (application.status !== "approved") return t.value.skills.marketplace.publish.notApprovedYet;
  if (application.pricing === "free") return t.value.skills.marketplace.publish.free;
  if (application.approved_price_min_micro === null) return t.value.skills.marketplace.publish.notApprovedYet;
  return priceRangeText(application.approved_price_min_micro, application.approved_price_max_micro, application.currency);
}

function applicationPricingText(application: MarketplaceApplication): string {
  if (application.pricing === "free") return t.value.skills.marketplace.publish.free;
  if (application.pricing === "paid") return t.value.skills.marketplace.publish.paid;
  return t.value.common.unknown;
}

function applicationDecisionReason(application: MarketplaceApplication): string {
  const reason = (application.decision_reason ?? "").trim();
  return reason ? reason : t.value.skills.marketplace.publish.reasonNotStated;
}

function dateText(raw: string | null | undefined): string {
  const value = (raw ?? "").trim();
  if (!value) return t.value.common.unknown;
  const ms = Date.parse(value);
  return Number.isFinite(ms) ? formatDate(lang.value, Math.floor(ms / 1000)) : isolate(value);
}

function payoutAgeText(payout: MarketplacePayout): string {
  const stamp = payout.paid_at ?? payout.created_at;
  const value = (stamp ?? "").trim();
  if (!value) return t.value.skills.marketplace.earnings.ageUnknown;
  const ms = Date.parse(value);
  return Number.isFinite(ms) ? formatDate(lang.value, Math.floor(ms / 1000)) : isolate(value);
}

const earningsCurrency = computed(() => earnings.value?.payouts.find((payout) => payout.currency.trim())?.currency ?? "");

function earningsMoney(micro: number): string {
  return moneyText(micro, earningsCurrency.value);
}

function payoutMoney(payout: MarketplacePayout, micro: number): string {
  return moneyText(micro, payout.currency);
}

function basisPoints(value: number): string {
  return fill(t.value.skills.marketplace.earnings.basisPoints, { bp: formatNumber(lang.value, value) });
}

function openPublish(skill: PrivateSkill): void {
  publishError.value = null;
  publishSubmitted.value = null;
  if (publishing.value === skill.id) {
    publishing.value = null;
    return;
  }
  publishing.value = skill.id;
  publishForm.display_name = "";
  publishForm.title = skill.title;
  publishForm.description = skill.description;
  publishForm.pricing = "paid";
  publishForm.priceMin = "";
  publishForm.priceMax = "";
  publishForm.terms = false;
}

function cancelPublish(): void {
  publishing.value = null;
  publishError.value = null;
}

async function submitPublish(): Promise<void> {
  const skill = publishingSkill.value;
  if (!skill || !publishReady.value || publishBusy.value) return;
  publishBusy.value = true;
  publishError.value = null;
  publishSubmitted.value = null;
  try {
    const application = await api.marketplacePublishApply({
      display_name: publishForm.display_name.trim(),
      title: publishForm.title.trim(),
      description: publishForm.description.trim(),
      skill_id: skillIdFor(skill),
      pricing: publishForm.pricing,
      price_min_micro: publishForm.pricing === "free" ? 0 : publishPriceMin.value!,
      price_max_micro: publishForm.pricing === "free" ? 0 : publishPriceMax.value!,
      currency: "EUR",
      terms: "accepted",
      // The server's apply request takes a public manifest object; the private copy is never deleted.
      manifest: { permissions: [], entry: "main.js" },
    });
    applications.value = [application, ...applications.value.filter((item) => item.id !== application.id)];
    applicationsLoaded.value = true;
    applicationsError.value = null;
    publishSubmitted.value = application.status;
    publishing.value = null;
  } catch (e) {
    const code = errorCode(e);
    if ((code === "not_signed_in" || code === "unauthorized") && marketplace.value) {
      marketplace.value = { ...marketplace.value, signed_in: false, state: "signed_out" };
    }
    publishError.value = code;
  } finally {
    publishBusy.value = false;
  }
}

function pricingBadge(row: MarketplaceRow): string {
  if (row.pricing === "free") return t.value.skills.marketplace.badges.free;
  if (row.pricing === "paid") return t.value.skills.marketplace.badges.paid;
  return t.value.common.unknown;
}

function officialBadge(row: MarketplaceRow): string {
  if (row.official || row.publisher.kind === "official") return t.value.skills.marketplace.badges.official;
  if (row.publisher.kind === "unofficial") return t.value.skills.marketplace.badges.unofficial;
  return t.value.common.unknown;
}

function publisherKindText(kind: string): string {
  return t.value.skills.marketplace.publisherKinds[kind] ?? t.value.common.unknown;
}

function permissionText(permission: string): string {
  return t.value.skills.marketplace.permissions[permission] ?? fill(t.value.skills.marketplace.permissionUnknown, { key: permission });
}

function reviewText(raw: string | null | undefined): string {
  const key = (raw ?? "").trim().toLowerCase();
  const review = t.value.skills.marketplace.review;
  if (!key) return review.unknown ?? "";
  return review[key] ?? review.unknown ?? "";
}

type EntitlementStatus = "granted" | "revoked" | "expired" | "unknown" | "signed_out" | "none";

function entitlementRecord(row: MarketplaceRow): MarketplaceEntitlement | undefined {
  const rows = entitlements.value.filter((item) => item.listing_id === row.id);
  // A listing can carry a historical revoked row beside a current grant; only an explicit
  // granted row is access.
  return rows.find((item) => item.state === "granted") ?? rows[0];
}

function entitlementStatus(row: MarketplaceRow): EntitlementStatus {
  const record = entitlementRecord(row);
  if (record) {
    if (record.state === "granted") return "granted";
    if (record.state === "revoked") return "revoked";
    if (record.state === "expired") return "expired";
    return "unknown";
  }
  if (knownGranted.value[row.id] !== undefined && entitlementsLoaded.value) return "revoked";
  if (!marketplace.value?.signed_in) return "signed_out";
  if (!entitlementsLoaded.value) return "unknown";
  return "none";
}

function entitlementBadge(row: MarketplaceRow): string | null {
  const status = entitlementStatus(row);
  if (status === "granted") return t.value.skills.marketplace.badges.included;
  if (status === "revoked") return t.value.skills.marketplace.badges.revoked;
  if (status === "expired") return t.value.skills.marketplace.badges.expired;
  if (status === "unknown") return t.value.skills.marketplace.badges.entitlementUnknown;
  return null;
}

function entitlementVersion(row: MarketplaceRow): number | null {
  const record = entitlementRecord(row);
  if (record && record.state === "granted") return record.version;
  const known = knownGranted.value[row.id];
  return typeof known === "number" ? known : null;
}

function updateAvailable(row: MarketplaceRow): boolean {
  if (entitlementStatus(row) !== "granted") return false;
  const owned = entitlementVersion(row);
  return owned !== null && owned > 0 && owned < row.version;
}

function entitlementVersionYanked(row: MarketplaceRow): boolean {
  if (entitlementStatus(row) !== "granted") return false;
  if (selectedListing.value?.listing.id !== row.id) return false;
  const owned = entitlementVersion(row);
  if (owned === null) return false;
  return !selectedListing.value.versions.some((version) => version.version === owned);
}

function entitlementNote(row: MarketplaceRow): string {
  const purchase = t.value.skills.marketplace.purchase;
  const status = entitlementStatus(row);
  if (status === "revoked") return purchase.revoked;
  if (status === "expired") return purchase.expiredEntitlement;
  if (status !== "granted") return "";
  const owned = entitlementVersion(row);
  const notes: string[] = [];
  if (owned !== null && entitlementVersionYanked(row)) {
    notes.push(fill(purchase.yanked, { n: formatNumber(lang.value, owned) }));
  }
  if (updateAvailable(row)) {
    notes.push(fill(purchase.updateAvailable, { n: formatNumber(lang.value, row.version) }));
  }
  const record = entitlementRecord(row);
  if (record?.expires_at) {
    notes.push(fill(purchase.expiresLabel, { date: dateText(record.expires_at) }));
  }
  if (notes.length > 0) return notes.join(" ");
  if (owned !== null) return fill(purchase.versionLabel, { n: formatNumber(lang.value, owned) });
  return "";
}

function attemptFor(row: MarketplaceRow): Attempt | undefined {
  const attempt = skillAttempts.value[row.id];
  if (!attempt || attempt.purchase.kind !== "skill" || attempt.purchase.listing_id !== row.id) return undefined;
  return attempt;
}

function openAttempt(row: MarketplaceRow): boolean {
  const state = attemptFor(row)?.state;
  return state === "creating" || state === "awaiting_payment";
}

function attemptStateTextFor(row: MarketplaceRow): string {
  const attempt = attemptFor(row);
  if (!attempt) return "";
  const states = t.value.skills.marketplace.purchase.states;
  return states[attempt.state] ?? t.value.common.unknown;
}

function closedAttemptNote(row: MarketplaceRow): string {
  const attempt = attemptFor(row);
  if (!attempt) return "";
  if (openAttempt(row) || attempt.state === "refused" || attempt.state === "confirmed") return "";
  return attemptStateTextFor(row);
}

function refusedAttemptText(row: MarketplaceRow): string {
  const attempt = attemptFor(row);
  if (!attempt || attempt.state !== "refused") return "";
  return marketplaceErrorText(attempt.reason);
}

function applyEntitlements(items: MarketplaceEntitlement[]): void {
  const nextKnown = { ...knownGranted.value };
  for (const item of items) {
    if (item.state === "granted" && typeof item.version === "number") {
      nextKnown[item.listing_id] = item.version;
    }
  }
  knownGranted.value = nextKnown;
  entitlements.value = items;
  entitlementsLoaded.value = true;
  const nextLocal = { ...grantedLocally.value };
  for (const listingId of Object.keys(nextLocal)) {
    if (!items.some((item) => item.listing_id === listingId && item.state === "granted")) delete nextLocal[listingId];
  }
  grantedLocally.value = nextLocal;
  const remaining: Record<string, MarketplaceRunForm> = {};
  for (const [key, form] of Object.entries(runForms.value)) {
    if (items.some((item) => item.listing_id === form.listing_id && item.state === "granted")) remaining[key] = form;
  }
  runForms.value = remaining;
}

/** Reads the server's entitlement list. A failure is unknown, never free or revoked. */
async function refreshEntitlements(): Promise<void> {
  if (!marketplace.value?.signed_in) {
    entitlements.value = [];
    entitlementsLoaded.value = false;
    return;
  }
  try {
    const items = await api.marketplaceEntitlements();
    applyEntitlements(items);
  } catch (e) {
    const code = errorCode(e);
    if ((code === "not_signed_in" || code === "unauthorized") && marketplace.value) {
      marketplace.value = { ...marketplace.value, signed_in: false, state: "signed_out" };
      knownGranted.value = {};
    }
    entitlements.value = [];
    entitlementsLoaded.value = false;
  }
}

function adoptAttempts(items: Attempt[]): void {
  const next: Record<string, Attempt> = {};
  for (const item of items) {
    if (item.purchase.kind !== "skill") continue;
    const listingId = item.purchase.listing_id;
    const existing = next[listingId];
    if (!existing || item.created_at >= existing.created_at) next[listingId] = item;
  }
  skillAttempts.value = next;
  startSkillPolling();
}

function rememberAttempt(row: MarketplaceRow, attempt: Attempt): void {
  if (attempt.purchase.kind !== "skill") return;
  skillAttempts.value = { ...skillAttempts.value, [row.id]: attempt };
  startSkillPolling();
}

let skillPollTimer: number | undefined;

function stopSkillPolling(): void {
  if (skillPollTimer !== undefined) {
    window.clearInterval(skillPollTimer);
    skillPollTimer = undefined;
  }
}

/** While a hosted skill checkout is awaiting payment, read its outcome like Account does. */
function startSkillPolling(): void {
  stopSkillPolling();
  const open = Object.values(skillAttempts.value).filter((attempt) => attempt.state === "awaiting_payment");
  if (open.length === 0) return;
  skillPollTimer = window.setInterval(() => {
    for (const attempt of open) {
      if (attempt.purchase.kind !== "skill") continue;
      const listingId = attempt.purchase.listing_id;
      api
        .pollPurchase(attempt.id)
        .then((next) => {
          if (next.purchase.kind !== "skill" || next.purchase.listing_id !== listingId) return;
          skillAttempts.value = { ...skillAttempts.value, [listingId]: next };
          if (next.state === "confirmed") void refreshEntitlements();
          startSkillPolling();
        })
        .catch(() => {});
    }
  }, 5000);
}

async function loadMarketplace(): Promise<void> {
  marketplaceLoading.value = true;
  marketplaceError.value = null;
  marketplaceActionError.value = null;
  detailError.value = null;
  applicationsError.value = null;
  earningsError.value = null;
  publishError.value = null;
  versionError.value = null;
  versionSubmitted.value = null;
  versioning.value = null;
  publisherVersions.value = {};
  purchaseErrors.value = {};
  selectedListing.value = null;
  prepared.value = {};
  preparingKey.value = null;
  prepareErrors.value = {};
  runForms.value = {};
  runLoading.value = null;
  runErrors.value = {};
  stopSkillPolling();
  try {
    const snapshot = await api.marketplaceState();
    marketplace.value = snapshot;
    if (snapshot.setup !== "configured") {
      marketplaceRows.value = [];
      marketplaceCatalogTried.value = false;
      entitlements.value = [];
      entitlementsLoaded.value = false;
      skillAttempts.value = {};
      applications.value = [];
      applicationsLoaded.value = false;
      publisherVersions.value = {};
      earnings.value = null;
      earningsLoaded.value = false;
      return;
    }
    const catalogRequest = api.marketplaceCatalog();
    const entitlementsRequest = snapshot.signed_in ? api.marketplaceEntitlements() : Promise.resolve<MarketplaceEntitlement[] | null>(null);
    const attemptsRequest = snapshot.signed_in ? api.marketplacePurchaseAttempts() : Promise.resolve<Attempt[] | null>(null);
    const applicationsRequest = snapshot.signed_in ? api.marketplacePublisherApplications() : Promise.resolve<MarketplaceApplication[] | null>(null);
    const earningsRequest = snapshot.signed_in ? api.marketplacePublisherEarnings() : Promise.resolve<MarketplaceEarnings | null>(null);
    const [catalogResult, entitlementsResult, attemptsResult, applicationsResult, earningsResult] = await Promise.allSettled([
      catalogRequest,
      entitlementsRequest,
      attemptsRequest,
      applicationsRequest,
      earningsRequest,
    ]);
    marketplaceCatalogTried.value = true;
    if (catalogResult.status === "fulfilled") {
      marketplaceRows.value = catalogResult.value;
    } else {
      marketplaceRows.value = [];
      marketplaceError.value = errorCode(catalogResult.reason);
    }
    const markSignedOutIfNeeded = (result: PromiseSettledResult<unknown>): void => {
      if (result.status !== "rejected") return;
      const code = errorCode(result.reason);
      if (code === "not_signed_in" || code === "unauthorized") {
        marketplace.value = { ...snapshot, signed_in: false, state: "signed_out" };
        knownGranted.value = {};
      }
    };
    if (!snapshot.signed_in) {
      entitlements.value = [];
      entitlementsLoaded.value = false;
      skillAttempts.value = {};
      applications.value = [];
      applicationsLoaded.value = false;
      publisherVersions.value = {};
      earnings.value = null;
      earningsLoaded.value = false;
    } else {
      if (entitlementsResult.status === "fulfilled" && entitlementsResult.value !== null) {
        applyEntitlements(entitlementsResult.value);
      } else {
        entitlements.value = [];
        entitlementsLoaded.value = false;
        markSignedOutIfNeeded(entitlementsResult);
      }
      if (attemptsResult.status === "fulfilled" && attemptsResult.value !== null) {
        adoptAttempts(attemptsResult.value);
      } else {
        skillAttempts.value = {};
        markSignedOutIfNeeded(attemptsResult);
      }
      if (applicationsResult.status === "fulfilled" && applicationsResult.value !== null) {
        applications.value = applicationsResult.value;
        applicationsLoaded.value = true;
        const listings = applications.value
          .map((application) => (application.status === "approved" ? application.listing_id : null))
          .filter((listing): listing is string => Boolean(listing));
        if (listings.length > 0) {
          const versionResults = await Promise.allSettled(
            listings.map(async (listing) => ({ listing, rows: await api.marketplacePublisherVersions(listing) })),
          );
          const next: Record<string, MarketplacePublisherVersion[]> = {};
          for (const result of versionResults) {
            if (result.status === "fulfilled" && result.value.rows) next[result.value.listing] = result.value.rows;
          }
          publisherVersions.value = next;
        }
      } else {
        applications.value = [];
        applicationsLoaded.value = false;
        markSignedOutIfNeeded(applicationsResult);
        if (applicationsResult.status === "rejected" && !(marketplace.value?.signed_in === false)) {
          applicationsError.value = errorCode(applicationsResult.reason);
        }
      }
      if (earningsResult.status === "fulfilled" && earningsResult.value !== null) {
        earnings.value = earningsResult.value;
        earningsLoaded.value = true;
      } else {
        earnings.value = null;
        earningsLoaded.value = false;
        markSignedOutIfNeeded(earningsResult);
        if (earningsResult.status === "rejected" && marketplace.value?.signed_in !== false) {
          earningsError.value = errorCode(earningsResult.reason);
        }
      }
    }
  } catch (e) {
    marketplace.value = null;
    marketplaceError.value = errorCode(e);
    marketplaceRows.value = [];
    skillAttempts.value = {};
  } finally {
    marketplaceLoading.value = false;
  }
}

async function buySkill(row: MarketplaceRow): Promise<void> {
  if (buying.value) return;
  buying.value = row.id;
  const nextErrors = { ...purchaseErrors.value };
  delete nextErrors[row.id];
  purchaseErrors.value = nextErrors;
  try {
    const detail = selectedListing.value?.listing.id === row.id ? selectedListing.value : await api.marketplaceListing(row.id);
    const versionId = detail.versions.find((version) => version.version === row.version)?.id ?? null;
    const attempt = await api.marketplaceBuy(row.id, versionId);
    rememberAttempt(row, attempt);
    if (attempt.state === "confirmed") await refreshEntitlements();
  } catch (e) {
    const code = errorCode(e);
    if ((code === "not_signed_in" || code === "unauthorized") && marketplace.value) {
      marketplace.value = { ...marketplace.value, signed_in: false, state: "signed_out" };
    }
    // The server says the account already owns it: read the entitlements, never grant locally.
    if (code === "already_owned") await refreshEntitlements();
    purchaseErrors.value = { ...purchaseErrors.value, [row.id]: code };
  } finally {
    buying.value = null;
  }
}

async function pollSkillAttempt(row: MarketplaceRow): Promise<void> {
  const attempt = attemptFor(row);
  if (!attempt || checking.value) return;
  checking.value = row.id;
  const nextErrors = { ...purchaseErrors.value };
  delete nextErrors[row.id];
  purchaseErrors.value = nextErrors;
  try {
    const next = await api.pollPurchase(attempt.id);
    rememberAttempt(row, next);
    if (next.state === "confirmed") await refreshEntitlements();
  } catch (e) {
    const code = errorCode(e);
    if ((code === "not_signed_in" || code === "unauthorized") && marketplace.value) {
      marketplace.value = { ...marketplace.value, signed_in: false, state: "signed_out" };
    }
    purchaseErrors.value = { ...purchaseErrors.value, [row.id]: code };
  } finally {
    checking.value = null;
  }
}

async function resumeSkillAttempt(row: MarketplaceRow): Promise<void> {
  const attempt = attemptFor(row);
  if (!attempt || checking.value) return;
  checking.value = row.id;
  const nextErrors = { ...purchaseErrors.value };
  delete nextErrors[row.id];
  purchaseErrors.value = nextErrors;
  try {
    const next = await api.resumePurchase(attempt.id);
    rememberAttempt(row, next);
    if (next.state === "confirmed") await refreshEntitlements();
  } catch (e) {
    const code = errorCode(e);
    if ((code === "not_signed_in" || code === "unauthorized") && marketplace.value) {
      marketplace.value = { ...marketplace.value, signed_in: false, state: "signed_out" };
    }
    purchaseErrors.value = { ...purchaseErrors.value, [row.id]: code };
  } finally {
    checking.value = null;
  }
}

async function openListing(row: MarketplaceRow): Promise<void> {
  if (selectedListing.value?.listing.id === row.id) {
    selectedListing.value = null;
    return;
  }
  detailLoading.value = row.id;
  detailError.value = null;
  try {
    selectedListing.value = await api.marketplaceListing(row.id);
  } catch (e) {
    selectedListing.value = null;
    detailError.value = errorCode(e);
  } finally {
    detailLoading.value = null;
  }
}

async function grantFree(row: MarketplaceRow): Promise<void> {
  if (granting.value) return;
  granting.value = row.id;
  marketplaceActionError.value = null;
  try {
    const entitlement = await api.marketplaceGrantFree(row.id);
    if (entitlement.state === "granted") {
      grantedLocally.value = { ...grantedLocally.value, [row.id]: true };
      knownGranted.value = { ...knownGranted.value, [row.id]: entitlement.version ?? row.version };
      entitlements.value = [...entitlements.value.filter((item) => item.listing_id !== row.id), entitlement];
      entitlementsLoaded.value = true;
    } else {
      marketplaceActionError.value = "grant_failed";
    }
  } catch (e) {
    const code = errorCode(e);
    if ((code === "not_signed_in" || code === "unauthorized") && marketplace.value) {
      marketplace.value = { ...marketplace.value, signed_in: false, state: "signed_out" };
    }
    marketplaceActionError.value = code;
  } finally {
    granting.value = null;
  }
}

async function prepareSkill(row: MarketplaceRow): Promise<void> {
  const key = marketplaceKey(row);
  if (preparingKey.value) return;
  preparingKey.value = key;
  const nextErrors = { ...prepareErrors.value };
  delete nextErrors[key];
  prepareErrors.value = nextErrors;
  try {
    const result = await api.marketplacePrepare(row.id, row.version);
    if (result.verified && result.state === "encrypted_cached" && result.encrypted_only) {
      prepared.value = { ...prepared.value, [key]: result };
      delete runErrors.value[key];
    } else {
      prepareErrors.value = { ...prepareErrors.value, [key]: "invalid" };
    }
  } catch (e) {
    const code = errorCode(e);
    if ((code === "not_signed_in" || code === "unauthorized") && marketplace.value) {
      marketplace.value = { ...marketplace.value, signed_in: false, state: "signed_out" };
    }
    if (code === "entitlement_required") await refreshEntitlements();
    prepareErrors.value = { ...prepareErrors.value, [key]: code };
  } finally {
    preparingKey.value = null;
  }
}

onMounted(() => {
  void load();
  void loadMarketplace();
});

onUnmounted(stopSkillPolling);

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

    <section class="card marketplace">
      <h2>{{ t.skills.marketplace.title }}</h2>
      <p class="muted">{{ t.skills.marketplace.intro }}</p>

      <p v-if="marketplaceLoading && !marketplace" class="muted">{{ t.common.loading }}</p>
      <p v-else-if="!marketplace && marketplaceError" role="alert" class="warn">
        {{ marketplaceErrorText(marketplaceError) }}
        <button class="link" :disabled="marketplaceLoading" @click="loadMarketplace">{{ t.common.retry }}</button>
      </p>
      <template v-else-if="marketplace">
        <p v-if="marketplace.setup === 'not_set_up'" class="muted">{{ t.skills.marketplace.states.notSetUp }}</p>
        <template v-else-if="marketplace.setup === 'invalid'">
          <p role="alert" class="warn">{{ t.skills.marketplace.states.invalid }}</p>
          <p class="small muted">{{ marketplaceInvalidReason }}</p>
        </template>
        <template v-else>
          <p v-if="!marketplace.signed_in" class="muted">
            {{ t.skills.marketplace.states.signedOut }}
            <NuxtLink to="/account">{{ t.skills.marketplace.signIn }}</NuxtLink>
          </p>
          <p v-if="marketplaceActionError" role="alert" class="warn">{{ actionErrorText(marketplaceActionError) }}</p>
          <p v-if="detailError" role="alert" class="warn">{{ marketplaceErrorText(detailError) }}</p>
          <p v-if="marketplaceLoading" class="muted">{{ t.common.loading }}</p>
          <p v-else-if="marketplaceError" role="alert" class="warn">
            {{ marketplaceErrorText(marketplaceError) }}
            <button class="link" :disabled="marketplaceLoading" @click="loadMarketplace">{{ t.common.retry }}</button>
          </p>
          <template v-else-if="marketplaceCatalogTried">
            <p v-if="marketplaceRows.length === 0" class="muted">{{ t.skills.marketplace.states.empty }}</p>
            <ul v-else class="known marketplace-list">
              <li v-for="row in marketplaceRows" :key="row.id" class="marketplace-row">
                <div class="grow">
                  <h3 class="marketplace-title" dir="auto"><bdi>{{ row.title }}</bdi></h3>
                  <p class="muted" dir="auto"><bdi>{{ row.description }}</bdi></p>
                  <p class="small muted">
                    <bdi>{{ row.publisher.display_name }}</bdi>
                    · {{ publisherKindText(row.publisher.kind) }}
                    · {{ t.skills.marketplace.permissionsLabel }}:
                    <template v-if="row.permissions.length === 0">{{ t.skills.marketplace.permissionsNone }}</template>
                    <template v-for="(permission, index) in row.permissions" :key="permission">
                      <span v-if="index > 0">, </span>{{ permissionText(permission) }}
                    </template>
                  </p>
                  <p class="marketplace-badges flex flex-wrap gap-2 text-xs">
                    <span class="inline-flex items-center rounded-full border border-[var(--line-2)] px-2 py-0.5">{{ pricingBadge(row) }}</span>
                    <span class="inline-flex items-center rounded-full border border-[var(--line-2)] px-2 py-0.5">{{ officialBadge(row) }}</span>
                    <span
                      v-if="entitlementBadge(row)"
                      class="inline-flex items-center rounded-full border border-[var(--line-2)] px-2 py-0.5"
                    >
                      {{ entitlementBadge(row) }}
                    </span>
                  </p>

                  <div v-if="selectedListing?.listing.id === row.id" class="marketplace-detail confirm">
                    <p><strong>{{ t.skills.marketplace.publisherLabel }}:</strong> <bdi>{{ selectedListing.listing.publisher.display_name }}</bdi> · {{ publisherKindText(selectedListing.listing.publisher.kind) }}</p>
                    <p>
                      <strong>{{ t.skills.marketplace.permissionsLabel }}:</strong>
                      <template v-if="selectedListing.listing.permissions.length === 0">{{ t.skills.marketplace.permissionsNone }}</template>
                      <template v-for="(permission, index) in selectedListing.listing.permissions" :key="permission">
                        <span v-if="index > 0">, </span>{{ permissionText(permission) }}
                      </template>
                    </p>
                    <p><strong>{{ t.skills.marketplace.reviewLabel }}:</strong> {{ reviewText(selectedListing.listing.review_status) }}</p>
                    <p class="small muted">
                      {{ fill(t.skills.marketplace.versionLabel, { n: formatNumber(lang, selectedListing.listing.version) }) }}
                      <span v-if="selectedListing.listing.changelog"> · <bdi>{{ selectedListing.listing.changelog }}</bdi></span>
                    </p>
                  </div>

                  <div class="actions">
                    <button :disabled="busy || detailLoading === row.id" @click="openListing(row)">
                      {{ selectedListing?.listing.id === row.id ? t.skills.marketplace.hideDetail : t.skills.marketplace.detail }}
                    </button>
                    <template v-if="row.pricing === 'free'">
                      <template v-if="entitlementStatus(row) === 'granted'">
                        <span class="small muted">{{ t.skills.marketplace.badges.included }}</span>
                        <template v-if="marketplace.signed_in">
                          <template v-if="prepared[marketplaceKey(row)]">
                            <span role="status" class="small ok">{{ preparedText() }}</span>
                            <button :disabled="busy || runLoading === marketplaceKey(row)" @click="openRun(row)">
                              {{ t.skills.marketplace.run.open }}
                            </button>
                          </template>
                          <button v-else :disabled="preparingKey === marketplaceKey(row)" @click="prepareSkill(row)">
                            {{ preparingKey === marketplaceKey(row) ? t.skills.marketplace.preparing : t.skills.marketplace.prepare }}
                          </button>
                        </template>
                        <NuxtLink v-else to="/account">{{ t.skills.marketplace.signIn }}</NuxtLink>
                      </template>
                      <template v-else-if="!marketplace.signed_in">
                        <NuxtLink to="/account">{{ t.skills.marketplace.signIn }}</NuxtLink>
                      </template>
                      <button v-else :disabled="busy || granting === row.id" @click="grantFree(row)">
                        {{ granting === row.id ? t.skills.marketplace.granting : t.skills.marketplace.grant }}
                      </button>
                    </template>
                    <template v-else-if="row.pricing === 'paid'">
                      <span class="small muted">{{ fill(t.skills.marketplace.priceLabel, { price: priceText(row) }) }}</span>
                      <template v-if="entitlementStatus(row) === 'granted'">
                        <template v-if="marketplace.signed_in">
                          <template v-if="prepared[marketplaceKey(row)]">
                            <span role="status" class="small ok">{{ preparedText() }}</span>
                            <button :disabled="busy || runLoading === marketplaceKey(row)" @click="openRun(row)">
                              {{ t.skills.marketplace.run.open }}
                            </button>
                          </template>
                          <button v-else :disabled="preparingKey === marketplaceKey(row)" @click="prepareSkill(row)">
                            {{ preparingKey === marketplaceKey(row) ? t.skills.marketplace.preparing : t.skills.marketplace.prepare }}
                          </button>
                        </template>
                        <NuxtLink v-else to="/account">{{ t.skills.marketplace.signIn }}</NuxtLink>
                      </template>
                      <template v-else-if="!marketplace.signed_in">
                        <span class="small muted">{{ t.skills.marketplace.buySignIn }}</span>
                        <NuxtLink to="/account">{{ t.skills.marketplace.signIn }}</NuxtLink>
                      </template>
                      <template v-else-if="openAttempt(row)">
                        <span class="small muted">{{ attemptStateTextFor(row) }}</span>
                        <button class="link" :disabled="checking === row.id" @click="resumeSkillAttempt(row)">
                          {{ attemptFor(row)?.state === "awaiting_payment" ? t.skills.marketplace.purchase.open : t.common.retry }}
                        </button>
                        <button
                          v-if="attemptFor(row)?.state === 'awaiting_payment'"
                          class="link"
                          :disabled="checking === row.id"
                          @click="pollSkillAttempt(row)"
                        >
                          {{ t.skills.marketplace.purchase.check }}
                        </button>
                      </template>
                      <template v-else>
                        <button :disabled="busy || buying === row.id" @click="buySkill(row)">
                          {{ buying === row.id ? t.skills.marketplace.purchase.states.creating : fill(t.skills.marketplace.buy, { price: priceText(row) }) }}
                        </button>
                      </template>
                      <span v-if="attemptFor(row)?.state === 'confirmed'" class="small ok">{{ attemptStateTextFor(row) }}</span>
                      <span v-if="attemptFor(row)?.state === 'confirmed'" class="small">
                        <button class="link" :disabled="checking === row.id" @click="refreshEntitlements">
                          {{ t.skills.marketplace.purchase.refresh }}
                        </button>
                      </span>
                      <span v-if="closedAttemptNote(row)" class="small muted">{{ closedAttemptNote(row) }}</span>
                      <span v-if="refusedAttemptText(row)" role="alert" class="warn">{{ refusedAttemptText(row) }}</span>
                    </template>
                    <template v-else>
                      <button disabled>{{ t.skills.marketplace.useSoon }}</button>
                    </template>
                  </div>
                  <p v-if="entitlementNote(row)" class="small muted">{{ entitlementNote(row) }}</p>
                  <p v-if="runLoading === marketplaceKey(row)" class="small muted">{{ t.skills.marketplace.run.loading }}</p>
                  <p v-if="runErrors[marketplaceKey(row)]" role="alert" class="warn">{{ marketplaceErrorText(runErrors[marketplaceKey(row)] ?? "") }}</p>
                  <div v-if="runFormsFor(row).length > 0" class="confirm marketplace-run">
                    <template v-for="form in runFormsFor(row)" :key="marketplaceKey(row)">
                      <form @submit.prevent="runMarketplace(form)">
                        <label class="arg-field">
                          <span>{{ t.skills.marketplace.run.action }}</span>
                          <select :value="form.actionId" @change="selectRunAction(form, $event)">
                            <option v-for="action in form.plan.actions" :key="action.id" :value="action.id">
                              {{ pickLocalized(action.label) }}
                            </option>
                          </select>
                        </label>
                        <p v-if="form.plan.actions.length === 0" class="muted">{{ t.skills.marketplace.run.noActions }}</p>
                        <p v-if="selectedRunAction(form)" class="small muted">
                          {{ t.skills.marketplace.run.permissions }}:
                          <template v-if="runActionPermissions(form).length === 0">{{ t.skills.marketplace.permissionsNone }}</template>
                          <template v-for="(permission, index) in runActionPermissions(form)" :key="permission">
                            <span v-if="index > 0">, </span>{{ permissionText(permission) }}
                          </template>
                        </p>
                        <p v-if="form.plan.limits" class="small muted">
                          {{ t.skills.marketplace.run.limits }}:
                          {{ fill(t.skills.marketplace.run.timeoutLimit, { n: formatNumber(lang, form.plan.limits.timeout_ms) }) }} ·
                          {{ fill(t.skills.marketplace.run.memoryLimit, { n: formatNumber(lang, form.plan.limits.memory_mib) }) }} ·
                          {{ fill(t.skills.marketplace.run.outputLimit, { n: formatNumber(lang, form.plan.limits.output_bytes) }) }}
                        </p>
                        <template v-for="input in runInputs(form)" :key="input.id">
                          <label class="arg-field">
                            <span>
                              {{ pickLocalized(input.label) }}
                              <span v-if="input.required" aria-hidden="true">*</span>
                            </span>
                            <select
                              v-if="input.kind === 'choice'"
                              :value="form.values[input.id] ?? ''"
                              :required="input.required"
                              @change="setRunInputValue(form, input.id, $event)"
                            >
                              <option value="">—</option>
                              <option v-for="value in input.values ?? []" :key="value" :value="value">{{ value }}</option>
                            </select>
                            <input
                              v-else
                              :value="form.values[input.id] ?? ''"
                              dir="auto"
                              autocomplete="off"
                              :required="input.required"
                              :maxlength="input.max_chars ?? undefined"
                              @input="setRunInputValue(form, input.id, $event)"
                            />
                            <span v-if="input.max_chars" class="small muted">
                              {{ fill(t.skills.marketplace.run.maxChars, { n: formatNumber(lang, input.max_chars) }) }}
                            </span>
                          </label>
                        </template>
                        <template v-for="field in runTypeTextFields(form)" :key="field.step">
                          <label class="arg-field">
                            <span>{{ fill(t.skills.marketplace.run.valueFor, { field: isolate(field.name) }) }}</span>
                            <input
                              :value="form.values[String(field.step)] ?? ''"
                              dir="auto"
                              autocomplete="off"
                              @input="setRunValue(form, field.step, $event)"
                            />
                          </label>
                        </template>
                        <p v-if="runTypeTextFields(form).length > 0 || runInputs(form).length > 0" class="small muted">
                          {{ t.skills.marketplace.run.valueHint }}
                        </p>
                        <p v-if="form.error" role="alert" class="warn">{{ marketplaceErrorText(form.error) }}</p>
                        <div class="actions">
                          <button type="submit" :disabled="form.busy || !runReady(form)">
                            {{ form.busy ? t.skills.marketplace.run.running : t.skills.marketplace.run.run }}
                          </button>
                          <button v-if="form.busy" type="button" class="link" :disabled="form.stopping" @click="stopMarketplace(form)">
                            {{ form.stopping ? t.skills.marketplace.run.stopping : t.skills.marketplace.run.stop }}
                          </button>
                          <button type="button" class="link" :disabled="form.busy" @click="closeRun(marketplaceKey(row))">
                            {{ t.skills.marketplace.run.cancel }}
                          </button>
                        </div>
                      </form>
                      <div v-if="form.approval" class="confirm">
                        <h4>{{ t.skills.marketplace.run.confirmTitle }}</h4>
                        <p><bdi>{{ pickLocalized(form.approval.details.label) }}</bdi></p>
                        <p class="small muted">
                          {{ t.skills.marketplace.run.permissions }}:
                          <template v-for="(permission, index) in form.approval.details.permissions" :key="permission">
                            <span v-if="index > 0">, </span>{{ permissionText(permission) }}
                          </template>
                        </p>
                        <ul v-if="form.approval.details.reasons.length > 0" class="known">
                          <li v-for="reason in form.approval.details.reasons" :key="reason">
                            <span class="grow small muted">{{ runApprovalReasonText(reason) }}</span>
                          </li>
                        </ul>
                        <div class="actions">
                          <button :disabled="form.busy" @click="confirmMarketplaceRun(form)">
                            {{ t.skills.marketplace.run.confirmRun }}
                          </button>
                          <button class="link" :disabled="form.busy" @click="cancelRunApproval(form)">
                            {{ t.skills.marketplace.run.cancel }}
                          </button>
                        </div>
                      </div>
                      <div v-if="form.result" role="status">
                        <p :class="form.result.ok ? 'ok' : 'warn'">
                          {{ form.result.ok ? t.skills.marketplace.run.resultDone : t.skills.marketplace.run.resultFailed }}
                        </p>
                        <p v-if="!form.result.ok" class="warn">{{ marketplaceErrorText(form.result.code) }}</p>
                        <p v-if="form.result.done"><bdi>{{ pickLocalized(form.result.done) }}</bdi></p>
                        <pre v-if="form.result.data" class="detail" dir="auto">{{ form.result.data }}</pre>
                        <p v-for="(notice, index) in form.result.notices" :key="index"><bdi>{{ pickLocalized(notice) }}</bdi></p>
                      </div>
                    </template>
                  </div>
                  <p v-if="purchaseErrors[row.id]" role="alert" class="warn">{{ marketplaceErrorText(purchaseErrors[row.id] ?? "") }}</p>
                  <p v-if="prepareErrors[marketplaceKey(row)]" role="alert" class="warn">
                    {{ marketplaceErrorText(prepareErrors[marketplaceKey(row)] ?? "") }}
                  </p>
                </div>
              </li>
            </ul>
          </template>
          <p v-else class="muted">{{ t.common.loading }}</p>
        </template>
      </template>
    </section>

    <section v-if="marketplace?.setup === 'configured' && marketplace?.signed_in" class="card earnings">
      <h2>{{ t.skills.marketplace.earnings.title }}</h2>
      <p class="muted">{{ t.skills.marketplace.earnings.intro }}</p>
      <p v-if="earningsError" role="alert" class="warn">
        {{ marketplaceErrorText(earningsError) }}
        <button class="link" :disabled="marketplaceLoading" @click="loadMarketplace">{{ t.common.retry }}</button>
      </p>
      <p v-else-if="!earningsLoaded || !earnings" class="muted">{{ t.common.loading }}</p>
      <template v-else>
        <p v-if="!earnings.publisher" class="muted">{{ t.skills.marketplace.earnings.noPublisher }}</p>
        <template v-else>
          <p>
            <strong>{{ t.skills.marketplace.earnings.publisherLabel }}:</strong>
            <bdi>{{ earnings.publisher.display_name }}</bdi>
            · {{ publisherKindText(earnings.publisher.kind) }}
          </p>
          <p>
            <strong>{{ t.skills.marketplace.earnings.kycLabel }}:</strong>
            {{ kycStatusText(earnings.publisher.kyc_status) }}
          </p>
        </template>
        <ul class="known earnings-totals">
          <li>
            <span class="grow">{{ t.skills.marketplace.earnings.accrued }}</span>
            <span>{{ earningsMoney(earnings.accrued_micro) }}</span>
          </li>
          <li>
            <span class="grow">{{ t.skills.marketplace.earnings.withheld }}</span>
            <span>{{ earningsMoney(earnings.withheld_micro) }}</span>
          </li>
          <li>
            <span class="grow">{{ t.skills.marketplace.earnings.paid }}</span>
            <span>{{ earningsMoney(earnings.paid_micro) }}</span>
          </li>
        </ul>
        <h3>{{ t.skills.marketplace.earnings.payoutsTitle }}</h3>
        <p v-if="earnings.payouts.length === 0" class="muted">{{ t.skills.marketplace.earnings.payoutsEmpty }}</p>
        <ul v-else class="known payout-list">
          <li v-for="payout in earnings.payouts" :key="payout.id">
            <div class="grow">
              <p>
                <strong>{{ t.skills.marketplace.earnings.saleLabel }}:</strong>
                <bdi>{{ payout.sale_ref }}</bdi>
                · {{ payoutStatusText(payout.status) }}
              </p>
              <p class="small muted">
                {{ t.skills.marketplace.earnings.listingLabel }}: <bdi>{{ payout.listing_id || t.skills.marketplace.earnings.identityUnknown }}</bdi>
                · {{ t.skills.marketplace.earnings.skillLabel }}: <bdi>{{ payout.skill_id || t.skills.marketplace.earnings.identityUnknown }}</bdi>
              </p>
              <p class="small muted">
                {{ t.skills.marketplace.earnings.ageLabel }}: {{ payoutAgeText(payout) }}
                <template v-if="payout.created_at"> · {{ t.skills.marketplace.earnings.createdLabel }}: {{ dateText(payout.created_at) }}</template>
                <template v-if="payout.paid_at"> · {{ t.skills.marketplace.earnings.paidAtLabel }}: {{ dateText(payout.paid_at) }}</template>
              </p>
              <p class="small">
                {{ t.skills.marketplace.earnings.grossLabel }}: {{ payoutMoney(payout, payout.gross_micro) }}
                · {{ t.skills.marketplace.earnings.vatLabel }}: {{ payoutMoney(payout, payout.vat_micro) }}
                · {{ t.skills.marketplace.earnings.netLabel }}: {{ payoutMoney(payout, payout.net_micro) }}
              </p>
              <p class="small">
                {{ t.skills.marketplace.earnings.costLabel }}: {{ payoutMoney(payout, payout.cost_micro) }}
                · {{ t.skills.marketplace.earnings.profitLabel }}: {{ payoutMoney(payout, payout.profit_micro) }}
                · {{ t.skills.marketplace.earnings.shareLabel }}: {{ payoutMoney(payout, payout.share_micro) }}
                ({{ basisPoints(payout.share_bp) }})
                · {{ t.skills.marketplace.earnings.platformLabel }}: {{ payoutMoney(payout, payout.platform_micro) }}
                ({{ basisPoints(payout.platform_bp) }})
              </p>
              <p class="small">
                {{ t.skills.marketplace.earnings.withheldLabel }}: {{ payoutMoney(payout, payout.withheld_micro) }}
                · {{ t.skills.marketplace.earnings.paidLabel }}: {{ payoutMoney(payout, payout.paid_micro) }}
                · {{ t.skills.marketplace.earnings.offsetLabel }}: {{ payoutMoney(payout, payout.offset_micro) }}
                · {{ t.skills.marketplace.earnings.unpaidLabel }}: {{ payoutMoney(payout, payout.unpaid_micro) }}
              </p>
              <p v-if="payout.withholding_tax_record_id" class="small muted">
                {{ t.skills.marketplace.earnings.taxRecordLabel }}: <bdi>{{ payout.withholding_tax_record_id }}</bdi>
              </p>
            </div>
          </li>
        </ul>
      </template>
    </section>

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
            <span v-if="skillPublishBadge(skill)" class="small"> · {{ skillPublishBadge(skill) }}</span>
            <span v-if="versionBadge(skill)" class="small"> · {{ versionBadge(skill) }}</span>
            <p v-if="skill.description" class="muted"><bdi>{{ skill.description }}</bdi></p>
            <details>
              <summary class="small muted">{{ t.skills.private.showBody }}</summary>
              <pre class="detail" dir="auto">{{ skill.body }}</pre>
            </details>
          </div>
          <button :disabled="busy || publishBusy" @click="openPublish(skill)">{{ t.skills.marketplace.publish.open }}</button>
          <button v-if="listingForSkill(skill)" :disabled="busy || versionBusy" @click="openVersion(skill)">
            {{ t.skills.marketplace.publish.versionOpen }}
          </button>
          <button :disabled="busy" @click="editPrivateSkill(skill)">{{ t.skills.private.edit }}</button>
          <button :disabled="busy" @click="deletePrivateSkill(skill)">
            {{ deletingSkill === skill.id ? t.skills.private.confirmDelete : t.skills.private.delete }}
          </button>
        </li>
      </ul>

      <p class="muted small">{{ t.skills.marketplace.publish.localEditNote }}</p>

      <form v-if="publishingSkill" class="skill-form publish-form" @submit.prevent="submitPublish">
        <h3>{{ t.skills.marketplace.publish.formTitle }}: <bdi>{{ publishingSkill.title }}</bdi></h3>
        <label class="arg-field">
          <span>{{ t.skills.marketplace.publish.displayNameLabel }}</span>
          <input v-model="publishForm.display_name" name="publisher_name" dir="auto" maxlength="160" />
        </label>
        <label class="arg-field">
          <span>{{ t.skills.marketplace.publish.titleLabel }}</span>
          <input v-model="publishForm.title" name="publish_title" dir="auto" maxlength="200" />
        </label>
        <label class="arg-field">
          <span>{{ t.skills.marketplace.publish.descriptionLabel }}</span>
          <textarea v-model="publishForm.description" name="publish_description" dir="auto" rows="2" maxlength="2000"></textarea>
        </label>
        <label class="arg-field">
          <span>{{ t.skills.marketplace.publish.pricingLabel }}</span>
          <select v-model="publishForm.pricing" name="publish_pricing">
            <option value="paid">{{ t.skills.marketplace.publish.paid }}</option>
            <option value="free">{{ t.skills.marketplace.publish.free }}</option>
          </select>
        </label>
        <p v-if="publishForm.pricing === 'free'" class="small muted">
          {{ t.skills.marketplace.publish.freeHint }}
        </p>
        <template v-if="publishForm.pricing === 'paid'">
          <label class="arg-field">
            <span>{{ t.skills.marketplace.publish.priceMinLabel }}</span>
            <input v-model="publishForm.priceMin" name="price_min" dir="auto" inputmode="decimal" />
          </label>
          <label class="arg-field">
            <span>{{ t.skills.marketplace.publish.priceMaxLabel }}</span>
            <input v-model="publishForm.priceMax" name="price_max" dir="auto" inputmode="decimal" />
          </label>
          <p class="small muted">{{ t.skills.marketplace.publish.priceHint }}</p>
          <p v-if="publishPriceError" role="alert" class="warn">{{ publishPriceError }}</p>
        </template>
        <label class="field-row">
          <input v-model="publishForm.terms" type="checkbox" name="publish_terms" />
          {{ t.skills.marketplace.publish.termsLabel }}
        </label>
        <p class="small muted">{{ t.skills.marketplace.publish.keptPrivate }}</p>
        <p v-if="publishError" role="alert" class="warn">{{ marketplaceErrorText(publishError) }}</p>
        <div class="actions">
          <button type="submit" :disabled="publishBusy || !publishReady">
            {{ publishBusy ? t.skills.marketplace.publish.submitting : t.skills.marketplace.publish.submit }}
          </button>
          <button type="button" class="link" :disabled="publishBusy" @click="cancelPublish">{{ t.skills.marketplace.publish.cancel }}</button>
        </div>
      </form>
      <p v-if="publishSubmitted" role="status" class="ok">
        {{ publishSubmitted === "pending" ? t.skills.marketplace.publish.submittedPending : applicationStatusText(publishSubmitted) }}
      </p>

      <form v-if="versioningSkill && listingForSkill(versioningSkill)" class="skill-form publish-form" @submit.prevent="submitVersion">
        <h3>{{ t.skills.marketplace.publish.versionTitle }}: <bdi>{{ versioningSkill.title }}</bdi></h3>
        <p class="small muted">{{ t.skills.marketplace.publish.versionNote }}</p>
        <label class="arg-field">
          <span>{{ t.skills.marketplace.publish.versionChangelogLabel }}</span>
          <textarea v-model="versionForm.changelog" name="version_changelog" dir="auto" rows="2" maxlength="1000"></textarea>
        </label>
        <label class="arg-field">
          <span>{{ t.skills.marketplace.publish.versionMinLabel }}</span>
          <input v-model="versionForm.min_buddy_version" name="version_min_buddy" dir="auto" maxlength="64" />
        </label>
        <p v-if="versionError" role="alert" class="warn">{{ marketplaceErrorText(versionError) }}</p>
        <div class="actions">
          <button type="submit" :disabled="versionBusy">
            {{ versionBusy ? t.skills.marketplace.publish.submitting : t.skills.marketplace.publish.versionSubmit }}
          </button>
          <button type="button" class="link" :disabled="versionBusy" @click="cancelVersion">{{ t.skills.marketplace.publish.cancel }}</button>
        </div>
      </form>
      <p v-if="versionSubmitted" role="status" class="ok">
        {{ fill(t.skills.marketplace.publish.versionSubmitted, { n: formatNumber(lang, versionSubmitted.version) }) }}
      </p>

      <template v-if="marketplace?.setup === 'configured' && marketplace?.signed_in">
        <h3>{{ t.skills.marketplace.publish.applicationsTitle }}</h3>
        <p v-if="applicationsError" role="alert" class="warn">{{ marketplaceErrorText(applicationsError) }}</p>
        <p v-else-if="!applicationsLoaded" class="muted">{{ t.common.loading }}</p>
        <p v-else-if="applications.length === 0" class="muted">{{ t.skills.marketplace.publish.applicationsEmpty }}</p>
        <ul v-else class="known application-list">
          <li v-for="application in applications" :key="application.id">
            <div class="grow">
              <strong><bdi>{{ application.title }}</bdi></strong>
              <p class="small muted"><bdi>{{ application.display_name }}</bdi> · <bdi>{{ application.skill_id }}</bdi></p>
              <p class="small">
                {{ t.skills.marketplace.publish.statusLabel }}: {{ applicationStatusText(application.status) }}
                · {{ t.skills.marketplace.publish.kycLabel }}: {{ kycStatusText(application.kyc_status) }}
                · {{ t.skills.marketplace.publish.pricingLabelShort }}: {{ applicationPricingText(application) }}
                <template v-if="application.status === 'approved'">
                  · {{ t.skills.marketplace.publish.approvedPriceLabel }}: {{ approvedPriceText(application) }}
                  · {{ t.skills.marketplace.badges.unofficial }}
                </template>
              </p>
              <p v-if="application.decision_reason || application.status !== 'pending'" class="small muted">
                {{ t.skills.marketplace.publish.reasonLabel }}: {{ applicationDecisionReason(application) }}
              </p>
              <p class="small muted">
                {{ t.skills.marketplace.publish.proposedPriceLabel }}:
                {{ priceRangeText(application.proposed_price_min_micro, application.proposed_price_max_micro, application.currency) }}
                · {{ t.skills.marketplace.publish.submittedAtLabel }}: {{ dateText(application.created_at) }}
                <template v-if="application.reviewed_at">
                  · {{ t.skills.marketplace.publish.reviewedAtLabel }}: {{ dateText(application.reviewed_at) }}
                </template>
              </p>
            </div>
          </li>
        </ul>
      </template>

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
