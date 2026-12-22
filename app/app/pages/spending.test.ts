import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import { formatDate, formatMicroUsd } from "~/lib/i18n";
import App from "~/app.vue";

// D-068: pocket money, the local courtesy ceiling. The pages reach the Tauri commands only
// through ~/lib/api; this mock proves the page's copy, digits and wiring.
const apiMock = vi.hoisted(() => ({
  accountOverview: vi.fn(),
  accountRefresh: vi.fn(),
  accountActivity: vi.fn(),
  signIn: vi.fn(),
  cancelSignIn: vi.fn(),
  signOut: vi.fn(),
  buyPlan: vi.fn(),
  topUp: vi.fn(),
  pollPurchase: vi.fn(),
  resumePurchase: vi.fn(),
  aiOverview: vi.fn(),
  aiRefresh: vi.fn(),
  aiChat: vi.fn(),
  aiCancel: vi.fn(),
  usageRecent: vi.fn(),
  talk: vi.fn(),
  trainingFeedback: vi.fn(),
  memoryForget: vi.fn(),
  helperRun: vi.fn(),
  skillApprovalRevoke: vi.fn(),
  spendingState: vi.fn(),
  spendingSetCeiling: vi.fn(),
  spendingQuote: vi.fn(),
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    accountOverview: apiMock.accountOverview,
    accountRefresh: apiMock.accountRefresh,
    accountActivity: apiMock.accountActivity,
    signIn: apiMock.signIn,
    cancelSignIn: apiMock.cancelSignIn,
    signOut: apiMock.signOut,
    buyPlan: apiMock.buyPlan,
    topUp: apiMock.topUp,
    pollPurchase: apiMock.pollPurchase,
    resumePurchase: apiMock.resumePurchase,
    aiOverview: apiMock.aiOverview,
    aiRefresh: apiMock.aiRefresh,
    aiChat: apiMock.aiChat,
    aiCancel: apiMock.aiCancel,
    usageRecent: apiMock.usageRecent,
    talk: apiMock.talk,
    trainingFeedback: apiMock.trainingFeedback,
    memoryForget: apiMock.memoryForget,
    helperRun: apiMock.helperRun,
    skillApprovalRevoke: apiMock.skillApprovalRevoke,
    spendingState: apiMock.spendingState,
    spendingSetCeiling: apiMock.spendingSetCeiling,
    spendingQuote: apiMock.spendingQuote,
    setupInfo: apiMock.setupInfo,
    setLanguage: apiMock.setLanguage,
  },
  errorCode: (e: unknown) => (e && typeof e === "object" && "code" in e ? (e as { code: string }).code : "internal"),
}));

const SETUP = {
  settings_file: "",
  settings_file_exists: false,
  model_gateway: { state: "configured" },
  payment_gateway: { state: "configured" },
  identity: { state: "configured" },
  language: "en",
};

const OVERVIEW = {
  local: {
    url: "http://127.0.0.1:11434",
    running: true,
    version: "0.5.0",
    models: [{ name: "llama3:8b", size_bytes: 1, family: null, parameter_size: null, quantization: null, remote: false }],
  },
  gateway: {
    setup: { state: "configured" },
    state: "reachable",
    models: [
      { id: "cloud-large", name: "Cloud Large", access: "time_pass", context_length: null, prompt_per_million: null, completion_per_million: null, supported_parameters: [] },
      { id: "metered-x", name: "Metered X", access: "metered", context_length: null, prompt_per_million: 1.5, completion_per_million: 6, supported_parameters: [] },
    ],
  },
  signed_in: true,
  routes: { local: { state: "ready" }, time_pass: { state: "ready" }, metered: { state: "ready" } },
};

const ACCOUNT = {
  signed_in: true,
  account_id: "acc-1",
  identity: { state: "configured" },
  developer_session: false,
  sign_in_unreachable: false,
  payments: { state: "configured" },
  plans: [],
  top_up: { min_cents: 500, max_cents: 10_000, offered: true },
  entitlements: {
    time_pass: { state: "active", expires_at: 1_800_000_000 },
    pass_seconds_left: 100,
    credits: { state: "balance", remaining: 5_000_000 },
    allowance: null,
    age_secs: 10,
  },
  attempts: [],
};

const STATE = {
  period: "weekly" as const,
  limit_micro: 5_000_000,
  spent_micro: 1_250_000,
  spend_known: true,
  unknown_count: 1,
  window_start: 1_799_000_000,
  resets_at: 1_800_000_000,
};

function allowedQuote() {
  return {
    allowed: true,
    metered: true,
    cost_micro: 600_000,
    spent_micro: 0,
    limit_micro: 5_000_000,
    period: "weekly" as const,
    resets_at: 1_800_000_000,
    raise_to_micro: null,
    spend_known: true,
    unknown_count: 0,
  };
}

function blockedQuote() {
  return {
    allowed: false,
    metered: true,
    cost_micro: 600_000,
    spent_micro: 4_500_000,
    limit_micro: 5_000_000,
    period: "weekly" as const,
    resets_at: 1_800_000_000,
    raise_to_micro: 6_000_000,
    spend_known: true,
    unknown_count: 0,
  };
}

function heard(message: string, over: Record<string, unknown> = {}) {
  return { heard: { kind: "unknown" }, trick: null, strength: null, memory: null, message, ...over };
}

/** Sets the shared language through the Settings page, as a person would. */
async function setLanguage(label: "English" | "فارسی"): Promise<void> {
  const settings = await mountSuspended(App, { route: "/settings" });
  await flushPromises();
  const radio = settings.findAll("button[role='radio']").find((r) => r.text() === label);
  expect(radio).toBeDefined();
  await radio!.trigger("click");
  await flushPromises();
  settings.unmount();
}

beforeEach(() => {
  vi.clearAllMocks();
  apiMock.setupInfo.mockResolvedValue(SETUP);
  apiMock.setLanguage.mockResolvedValue(undefined);
  apiMock.accountOverview.mockResolvedValue(ACCOUNT);
  apiMock.accountRefresh.mockResolvedValue(ACCOUNT);
  apiMock.accountActivity.mockResolvedValue({ state: "known", entries: [], next_cursor: null, age_secs: 0 });
  apiMock.aiOverview.mockResolvedValue(OVERVIEW);
  apiMock.aiRefresh.mockResolvedValue(OVERVIEW);
  apiMock.usageRecent.mockResolvedValue([]);
  apiMock.trainingFeedback.mockResolvedValue({ heard: { kind: "praise" }, trick: null, strength: null, memory: null, message: "praised" });
  apiMock.memoryForget.mockResolvedValue(true);
  apiMock.skillApprovalRevoke.mockResolvedValue(true);
  apiMock.spendingState.mockResolvedValue({ ...STATE });
  apiMock.spendingQuote.mockResolvedValue(allowedQuote());
  apiMock.spendingSetCeiling.mockResolvedValue({ ...STATE, limit_micro: 6_000_000 });
  apiMock.talk.mockResolvedValue({ heard: heard("obeyed"), answer: null });
  apiMock.aiChat.mockResolvedValue("request-1");
});

describe("Pocket money", () => {
  it("shows the week's spend, saves a Persian amount and a new period, and turns it off", async () => {
    apiMock.spendingSetCeiling
      .mockResolvedValueOnce({ ...STATE, period: "monthly", limit_micro: 12_500_000 })
      .mockResolvedValueOnce({ ...STATE, period: "monthly", limit_micro: null });

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const card = wrapper.find(".spending-card");
    expect(card.text()).toContain("Pocket money");
    expect(card.text()).toContain("Spent this week: $1.25 of $5.00");
    expect(card.text()).toContain("Some recent requests don't have a cost yet");
    expect(card.text()).toContain(formatDate("en", STATE.resets_at));
    expect((card.find("input").element as HTMLInputElement).value).toBe("5.00");

    await card.find("select").setValue("monthly");
    await card.find("input").setValue("۱۲٫۵");
    await card.find("form").trigger("submit");
    await flushPromises();
    expect(apiMock.spendingSetCeiling).toHaveBeenCalledWith("۱۲٫۵", "monthly");
    expect(card.text()).toContain("Spent this month: $1.25 of $12.50");
    expect(card.text()).toContain("Saved.");

    await card.findAll("button").find((b) => b.text() === "Turn off ceiling")!.trigger("click");
    await flushPromises();
    expect(apiMock.spendingSetCeiling).toHaveBeenLastCalledWith(null, "monthly");
    expect(card.text()).toContain("No ceiling set.");
    wrapper.unmount();
  });

  it("stops a paid Talk request at the ceiling and offers the free local model first", async () => {
    apiMock.talk.mockRejectedValueOnce({ code: "spending_ceiling" }).mockResolvedValue({ heard: heard("obeyed"), answer: null });
    apiMock.spendingQuote.mockResolvedValueOnce(blockedQuote());
    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();

    await wrapper.find("select").setValue("remote:metered-x");
    await wrapper.find("textarea").setValue("hello");
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();

    expect(apiMock.talk).toHaveBeenCalledWith("hello", [], { route: "remote", model: "metered-x" }, expect.any(String), expect.any(Function));
    expect(apiMock.spendingQuote).toHaveBeenCalledWith("remote", "metered-x", "person: hello");
    const panel = wrapper.find(".spending-block");
    expect(panel.exists()).toBe(true);
    const sentence = panel.text();
    expect(sentence).toContain("past your weekly ceiling");
    expect(sentence).toContain(formatMicroUsd("en", 4_500_000));
    expect(sentence).toContain(formatMicroUsd("en", 5_000_000));
    expect(sentence).toContain(formatMicroUsd("en", 600_000));
    expect((wrapper.find("textarea").element as HTMLTextAreaElement).value).toBe("hello");
    expect(panel.findAll("button").map((b) => b.text())).toEqual([
      "Use the free local model",
      `Raise to ${formatMicroUsd("en", 6_000_000)}`,
      "Not now",
    ]);

    await panel.findAll("button")[0]!.trigger("click");
    await flushPromises();
    const localCall = apiMock.talk.mock.calls.at(-1)!;
    expect(localCall[0]).toBe("hello");
    expect(localCall[2]).toEqual({ route: "local", model: "llama3:8b" });
    expect(wrapper.find(".spending-block").exists()).toBe(false);
    wrapper.unmount();
  });

  it("raises the ceiling in one tap and sends the request it held back", async () => {
    apiMock.talk.mockRejectedValueOnce({ code: "spending_ceiling" }).mockResolvedValue({ heard: heard("obeyed"), answer: null });
    apiMock.spendingQuote.mockResolvedValueOnce(blockedQuote());
    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();

    await wrapper.find("select").setValue("remote:metered-x");
    await wrapper.find("textarea").setValue("hello");
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();

    await wrapper.findAll(".spending-block button").find((b) => b.text()?.startsWith("Raise to"))!.trigger("click");
    await flushPromises();

    expect(apiMock.spendingSetCeiling).toHaveBeenCalledWith("6.00", "weekly");
    expect(apiMock.talk).toHaveBeenCalledTimes(2);
    expect(apiMock.talk.mock.calls.at(-1)![2]).toEqual({ route: "remote", model: "metered-x" });
    wrapper.unmount();
  });

  it("lets a cue run with a paid model selected even when the ceiling is reached", async () => {
    apiMock.talk.mockResolvedValue({ heard: heard("obeyed", { heard: { kind: "cue", detail: "sit" }, trick: "sit", strength: 0.5 }), answer: null });
    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();

    await wrapper.find("select").setValue("remote:metered-x");
    await wrapper.find("textarea").setValue("sit");
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();

    expect(apiMock.talk).toHaveBeenCalledWith("sit", [], { route: "remote", model: "metered-x" }, expect.any(String), expect.any(Function));
    expect(apiMock.spendingQuote).not.toHaveBeenCalled();
    expect(wrapper.find(".spending-block").exists()).toBe(false);
    expect(wrapper.text()).toContain("He did it.");
    wrapper.unmount();
  });

  it("says the cost is unknown when the model list has no price, and that no local model is ready", async () => {
    const noLocal = {
      ...OVERVIEW,
      local: { ...OVERVIEW.local, running: false },
      routes: { local: { state: "blocked", blocker: "local_runtime_not_running" }, time_pass: { state: "ready" }, metered: { state: "ready" } },
    };
    apiMock.aiOverview.mockResolvedValue(noLocal);
    apiMock.aiRefresh.mockResolvedValue(noLocal);
    apiMock.spendingQuote.mockResolvedValueOnce({ ...blockedQuote(), cost_micro: null, raise_to_micro: null });
    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    const select = wrapper.find("select");
    await select.setValue("remote:metered-x");
    await wrapper.find("textarea").setValue("  hello  ");
    await wrapper.find(".actions button").trigger("click");
    await flushPromises();

    expect(apiMock.aiChat).not.toHaveBeenCalled();
    expect(apiMock.spendingQuote).toHaveBeenCalledWith("remote", "metered-x", "hello");
    const panel = wrapper.find(".spending-block");
    expect(panel.text()).toContain("its cost isn't known yet");
    expect(panel.text()).toContain("No free local model is ready right now.");
    expect(panel.text()).toContain("already at its maximum");
    expect(panel.findAll("button").map((b) => b.text())).not.toContain("Use the free local model");
    wrapper.unmount();
  });

  it("shows the pocket-money notice when a Models request is refused mid-turn", async () => {
    apiMock.aiChat.mockImplementationOnce((_target: unknown, _prompt: unknown, onEvent: (e: unknown) => void) => {
      onEvent({ type: "failed", code: "spending_ceiling", required_micro_usd: null });
      return Promise.resolve("request-1");
    });
    apiMock.spendingQuote.mockResolvedValueOnce(allowedQuote()).mockResolvedValueOnce(blockedQuote());
    const wrapper = await mountSuspended(App, { route: "/models" });
    await flushPromises();

    await wrapper.find("select").setValue("remote:metered-x");
    await wrapper.find("textarea").setValue("hello");
    await wrapper.find(".actions button").trigger("click");
    await flushPromises();

    expect(wrapper.find(".spending-block").exists()).toBe(true);
    wrapper.unmount();
  });

  it("words the blocked sentence in Persian with the locale's digits", async () => {
    await setLanguage("فارسی");
    apiMock.talk.mockRejectedValueOnce({ code: "spending_ceiling" });
    apiMock.spendingQuote.mockResolvedValueOnce(blockedQuote());
    const wrapper = await mountSuspended(App, { route: "/talk" });
    await flushPromises();

    await wrapper.find("select").setValue("remote:metered-x");
    await wrapper.find("textarea").setValue("سلام");
    await wrapper.findAll(".actions button")[0]!.trigger("click");
    await flushPromises();

    const panel = wrapper.find(".spending-block");
    expect(panel.text()).toContain("سقف هفتگی");
    expect(panel.text()).toContain(formatMicroUsd("fa", 600_000));
    expect(panel.text()).toContain("استفاده از مدل محلی رایگان");
    wrapper.unmount();
    await setLanguage("English");
  });

  it("says spending is unknown on the Account page when the usage store is unavailable", async () => {
    apiMock.spendingState.mockResolvedValue({ ...STATE, spend_known: false, spent_micro: 0, unknown_count: 0 });
    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    const card = wrapper.find(".spending-card");
    expect(card.text()).toContain("Spending is unknown right now");
    expect(card.text()).not.toContain("$0.00");
    wrapper.unmount();
  });

  it("shows the Account spending error when the first read fails", async () => {
    apiMock.spendingState.mockRejectedValueOnce({ code: "internal" });
    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    const card = wrapper.find(".spending-card");
    expect(card.text()).toContain("Something went wrong on this side");
    expect(card.text()).not.toContain("Loading…");
    wrapper.unmount();
  });
});
