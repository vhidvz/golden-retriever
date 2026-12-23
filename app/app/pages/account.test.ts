import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import { formatDate, formatMicroUsd, formatPercent } from "~/lib/i18n";
import App from "~/app.vue";

// The pages reach the Tauri commands only through `~/lib/api`; this mock stands in for the
// IPC bridge, so the test proves the page's rendering and wiring, not Tauri.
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
  spendingState: vi.fn(),
  spendingSetCeiling: vi.fn(),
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
    spendingState: apiMock.spendingState,
    spendingSetCeiling: apiMock.spendingSetCeiling,
    setupInfo: apiMock.setupInfo,
    setLanguage: apiMock.setLanguage,
  },
  // A command error crosses as `{ code }`, as the real bridge does.
  errorCode: (e: unknown) => (e && typeof e === "object" && "code" in e ? (e as { code: string }).code : "internal"),
}));

/** Every command answers with a fresh snapshot, as a real IPC response would. */
function fresh<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

/** A command stub returning a fresh copy of the given snapshot on every call. */
function respond<T>(value: T): () => Promise<T> {
  return () => Promise.resolve(fresh(value));
}

const SETUP = {
  settings_file: "",
  settings_file_exists: false,
  model_gateway: { state: "not_configured" },
  payment_gateway: { state: "not_configured" },
  identity: { state: "configured" },
  language: "en",
};

const SIGNED_OUT = {
  signed_in: false,
  account_id: null,
  identity: { state: "configured" },
  developer_session: false,
  sign_in_unreachable: false,
  payments: { state: "not_configured" },
  plans: [{ key: "month", months: 1, state: "not_offered", reason: "unreachable" }],
  top_up: { min_cents: 500, max_cents: 10_000, offered: true },
  entitlements: {
    time_pass: { state: "unknown" },
    pass_seconds_left: null,
    credits: { state: "unknown" },
    allowance: null,
    age_secs: null,
  },
  attempts: [],
};

const SIGNED_IN = {
  signed_in: true,
  account_id: "acc-1",
  identity: { state: "configured" },
  developer_session: false,
  sign_in_unreachable: false,
  payments: { state: "configured" },
  plans: [
    { key: "month", months: 1, state: "offered", price_id: "price_month", amount_cents: 500 },
    { key: "quarter", months: 3, state: "not_offered", reason: "amount_differs" },
  ],
  top_up: { min_cents: 500, max_cents: 10_000, offered: true },
  entitlements: {
    time_pass: { state: "active", expires_at: 1_800_000_000 },
    pass_seconds_left: 259_200,
    credits: { state: "balance", remaining: 5_000_000 },
    allowance: null,
    age_secs: 30,
  },
  attempts: [],
};

/**
 * The pass route's sales switched off (SC-65): an inactive or missing price reads "not
 * offered yet"; every other not-offered reason keeps the plain "not offered".
 */
const SALES_OFF = {
  ...SIGNED_IN,
  plans: [
    { key: "inactive", months: 1, state: "not_offered", reason: "inactive" },
    { key: "missing", months: 3, state: "not_offered", reason: "no_price" },
    { key: "differs", months: 9, state: "not_offered", reason: "amount_differs" },
    { key: "currency", months: 12, state: "not_offered", reason: "currency_differs" },
    { key: "unreadable", months: 24, state: "not_offered", reason: "unreachable" },
  ],
};

const AWAITING = {
  ...SIGNED_IN,
  attempts: [
    {
      id: "att-1",
      purchase: { kind: "time_pass", plan: "month" },
      created_at: 1_799_000_000,
      state: "awaiting_payment",
      session_id: "sess-42",
      checkout_url: "https://pay.example/checkout",
      expires_at: null,
    },
  ],
};

const CONFIRMED = {
  ...SIGNED_IN,
  attempts: [
    {
      id: "att-1",
      purchase: { kind: "time_pass", plan: "month" },
      created_at: 1_799_000_000,
      state: "confirmed",
      session_id: "sess-42",
    },
  ],
};

/** A delayed payment that failed: complete + unpaid on the gateway, failed for the person. */
const FAILED = {
  ...SIGNED_IN,
  attempts: [
    {
      id: "att-3",
      purchase: { kind: "top_up", amount_cents: 1200 },
      created_at: 1_799_000_000,
      state: "failed",
      session_id: "sess-43",
    },
  ],
};

/** A signed-in account whose top-up is no longer offered and whose credit is unknown. */
const NO_TOP_UP = {
  ...SIGNED_IN,
  top_up: { min_cents: 500, max_cents: 10_000, offered: false },
  entitlements: {
    ...SIGNED_IN.entitlements,
    credits: { state: "unknown" },
  },
  attempts: [
    {
      id: "att-2",
      purchase: { kind: "top_up", amount_cents: 1200 },
      created_at: 1_799_000_000,
      state: "creating",
    },
  ],
};

const INVALID_PAYMENTS = { ...SIGNED_IN, payments: { state: "invalid", reason: "prices_moved_to_gateway" } };

/** A balance below zero, as a refund or a lost dispute can leave it (SC-13): a debt, not a zero. */
const NEGATIVE_BALANCE = {
  ...SIGNED_IN,
  entitlements: { ...SIGNED_IN.entitlements, credits: { state: "balance", remaining: -2_500_000 } },
};

/** Exactly zero: metered is blocked, but there is no debt, so no hint. */
const ZERO_BALANCE = {
  ...SIGNED_IN,
  entitlements: { ...SIGNED_IN.entitlements, credits: { state: "balance", remaining: 0 } },
};

/** Credit the app does not know: not a debt, and never read as one. */
const UNKNOWN_CREDIT = {
  ...SIGNED_IN,
  entitlements: { ...SIGNED_IN.entitlements, credits: { state: "unknown" } },
};

/** An account whose freshness is unknown: only the activity can contribute an "as of" line. */
const NO_AGE = {
  ...SIGNED_IN,
  entitlements: { ...SIGNED_IN.entitlements, age_secs: null },
};

/**
 * One page of server activity: newest first, signed micro-dollars, the kinds in the
 * contract's spelling, a route and a cause where the server has them (T2.3).
 */
const ACTIVITY_PAGE = {
  state: "known",
  entries: [
    {
      id: "act-1",
      at: 1_799_000_000,
      kind: "usage_day",
      amount_micro_usd: -1_500_000,
      route: "metered",
      cause: "usage_42",
    },
    {
      id: "act-2",
      at: 1_798_000_000,
      kind: "top_up",
      amount_micro_usd: 5_000_000,
      route: null,
      cause: null,
    },
  ],
  next_cursor: "cur-2",
  age_secs: 0,
};

/** The older page the fixture's cursor points at, with no cursor of its own. */
const ACTIVITY_PAGE_OLDER = {
  state: "known",
  entries: [
    {
      id: "act-3",
      at: 1_797_000_000,
      kind: "pass_purchase",
      amount_micro_usd: -500_000,
      route: "time_pass",
      cause: null,
    },
  ],
  next_cursor: null,
  age_secs: 0,
};

/**
 * Reversal rows, signed as the server's ledger has them: a refund and a lost dispute debit
 * the credit (negative), a won dispute restores it (positive) (SC-13, SC-14).
 */
const REVERSAL_PAGE = {
  state: "known",
  entries: [
    { id: "act-refund", at: 1_799_000_000, kind: "refund", amount_micro_usd: -2_500_000, route: null, cause: "refund_7" },
    { id: "act-dispute", at: 1_798_000_000, kind: "dispute_withdrawn", amount_micro_usd: -5_000_000, route: null, cause: null },
    { id: "act-restored", at: 1_797_000_000, kind: "dispute_reinstated", amount_micro_usd: 5_000_000, route: null, cause: null },
  ],
  next_cursor: null,
  age_secs: 0,
};

/** A pass with an allowance: the interface sees the share used and the reset, never dollars. */
const WITH_ALLOWANCE = {
  ...SIGNED_IN,
  entitlements: {
    ...SIGNED_IN.entitlements,
    allowance: { share_used_percent: 45, resets_at: 1_800_000_000 },
  },
};

/** Replaces the window timers with a capturing stub and returns their bookkeeping. */
function installTimers() {
  const originalSet = window.setInterval;
  const originalClear = window.clearInterval;
  const live = new Set<number>();
  const cleared: number[] = [];
  let tick: (() => void) | null = null;
  let delay: number | undefined;
  let nextId = 1;
  window.setInterval = ((handler: TimerHandler, timeout?: number) => {
    tick = typeof handler === "function" ? (handler as () => void) : null;
    delay = timeout;
    const id = nextId++;
    live.add(id);
    return id;
  }) as typeof window.setInterval;
  window.clearInterval = ((id: number) => {
    cleared.push(id);
    live.delete(id);
  }) as typeof window.clearInterval;
  return {
    get tick(): () => void {
      return tick!;
    },
    get delay(): number | undefined {
      return delay;
    },
    live,
    cleared,
    restore(): void {
      window.setInterval = originalSet;
      window.clearInterval = originalClear;
    },
  };
}

beforeEach(() => {
  vi.clearAllMocks();
  apiMock.setupInfo.mockResolvedValue(SETUP);
  apiMock.setLanguage.mockResolvedValue(undefined);
  apiMock.spendingState.mockResolvedValue({
    period: "weekly",
    limit_micro: null,
    spent_micro: 0,
    spend_known: true,
    unknown_count: 0,
    window_start: 1_799_000_000,
    resets_at: 1_800_000_000,
  });
  apiMock.spendingSetCeiling.mockResolvedValue({
    period: "weekly",
    limit_micro: 1_000_000,
    spent_micro: 0,
    spend_known: true,
    unknown_count: 0,
    window_start: 1_799_000_000,
    resets_at: 1_800_000_000,
  });
  apiMock.accountActivity.mockImplementation(respond(ACTIVITY_PAGE));
});

describe("Account", () => {
  it("asks for sign-in and disables buying with the reasons shown", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_OUT));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_OUT));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("You are not signed in.");
    // D-015's one-line note: the session lives in the credential store, or each launch.
    expect(text).toContain("Your session is kept in this computer's credential store, so it survives a restart.");
    expect(text).toContain("Without a credential store, you sign in each time you open the app.");
    expect(wrapper.findAll("button").some((b) => b.text() === "Sign in")).toBe(true);
    expect(text).toContain("Payment is not set up yet.");
    // No account means no server activity: the card is not shown at all.
    expect(wrapper.find(".activity-card").exists()).toBe(false);

    const buy = wrapper.findAll(".plan button");
    expect(buy).toHaveLength(1);
    expect((buy[0]!.element as HTMLButtonElement).disabled).toBe(true);
    expect(buy[0]!.text()).toBe("Buy");

    const topUp = wrapper.find("form.field-row button[type='submit']");
    expect(topUp.exists()).toBe(true);
    expect((topUp.element as HTMLButtonElement).disabled).toBe(true);
    expect(topUp.text()).toBe("Add credit");

    wrapper.unmount();
  });

  // SC-50: sign-in opens the system browser; the shell answers with the signed-in account.
  it("signs in from the account page and adopts the session", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_OUT));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_OUT));
    apiMock.signIn.mockImplementation(respond(SIGNED_IN));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    const signIn = wrapper.findAll("button").find((b) => b.text() === "Sign in");
    expect(signIn).toBeDefined();
    await signIn!.trigger("click");
    await flushPromises();

    expect(apiMock.signIn).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain("Account acc-1");
    expect(wrapper.text()).toContain("Sign out");
    expect(wrapper.text()).not.toContain("You are not signed in.");
    wrapper.unmount();
  });

  // SC-52: sign-out ends the session; the account page drops the server activity with it.
  it("signs out and drops the account's activity", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));
    apiMock.signOut.mockImplementation(respond(SIGNED_OUT));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    expect(wrapper.find(".activity-card").exists()).toBe(true);

    const signOut = wrapper.findAll("button").find((b) => b.text() === "Sign out");
    expect(signOut).toBeDefined();
    await signOut!.trigger("click");
    await flushPromises();

    expect(apiMock.signOut).toHaveBeenCalledTimes(1);
    expect(wrapper.text()).toContain("You are not signed in.");
    expect(wrapper.find(".activity-card").exists()).toBe(false);
    wrapper.unmount();
  });

  // BUDDY_ACCOUNT_*: a labelled developer override; sign-in cannot replace it, so neither
  // button is offered.
  it("labels a developer session and offers no sign-in or sign-out", async () => {
    const developer = { ...SIGNED_IN, developer_session: true };
    apiMock.accountOverview.mockImplementation(respond(developer));
    apiMock.accountRefresh.mockImplementation(respond(developer));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    expect(wrapper.text()).toContain("This session comes from the developer environment; sign-in is disabled.");
    expect(wrapper.findAll("button").some((b) => b.text() === "Sign in")).toBe(false);
    expect(wrapper.findAll("button").some((b) => b.text() === "Sign out")).toBe(false);
    // D-015's note is about the credential store, which a developer override never uses.
    expect(wrapper.text()).not.toContain("credential store");
    wrapper.unmount();
  });

  // SC-62 at launch: a stored session the identity service could not resume reads as
  // "can't reach sign-in", not as "not signed in", and the service is retried later.
  it("says sign-in is unreachable when a stored session could not be resumed", async () => {
    const stored = { ...SIGNED_OUT, sign_in_unreachable: true };
    apiMock.accountOverview.mockImplementation(respond(stored));
    apiMock.accountRefresh.mockImplementation(respond(stored));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    expect(wrapper.text()).toContain("You are not signed in.");
    expect(wrapper.text()).toContain("Can't reach sign-in. Your session is kept; try again in a moment.");
    wrapper.unmount();
  });

  // Finding 3: a closed browser no longer pins the page for the shipping bound; Cancel ends
  // the waiting attempt and the page offers Sign in again with the interruption message.
  it("cancels a waiting sign-in from the account page", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_OUT));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_OUT));
    let rejectSignIn!: (reason: unknown) => void;
    apiMock.signIn.mockImplementation(
      () =>
        new Promise((_resolve, reject) => {
          rejectSignIn = reject;
        }),
    );
    apiMock.cancelSignIn.mockResolvedValue(undefined);

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    await wrapper.findAll("button").find((b) => b.text() === "Sign in")!.trigger("click");
    await flushPromises();

    const cancel = wrapper.findAll("button").find((b) => b.text() === "Cancel sign-in");
    expect(cancel).toBeDefined();
    await cancel!.trigger("click");
    expect(apiMock.cancelSignIn).toHaveBeenCalledTimes(1);

    // The shell's waiting command then answers with the interruption.
    rejectSignIn({ code: "sign_in_interrupted" });
    await flushPromises();

    expect(wrapper.text()).toContain("The sign-in did not complete. Try again.");
    expect(wrapper.findAll("button").some((b) => b.text() === "Sign in")).toBe(true);
    expect(wrapper.findAll("button").some((b) => b.text() === "Cancel sign-in")).toBe(false);
    wrapper.unmount();
  });

  // A read started before a sign-in must not overwrite the session it was replaced by.
  it("ignores an overview read a sign-in has superseded", async () => {
    let resolveStale!: (value: unknown) => void;
    apiMock.accountOverview.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveStale = resolve;
        }),
    );
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_OUT));
    apiMock.signIn.mockImplementation(respond(SIGNED_IN));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    await wrapper.findAll("button").find((b) => b.text() === "Sign in")!.trigger("click");
    await flushPromises();
    expect(wrapper.text()).toContain("Account acc-1");

    // The pre-sign-in read answers late with the signed-out snapshot.
    resolveStale(SIGNED_OUT);
    await flushPromises();

    expect(wrapper.text()).toContain("Account acc-1");
    expect(wrapper.text()).not.toContain("You are not signed in.");
    wrapper.unmount();
  });

  // The checkout poll belongs to the session: sign-out stops it before it can land.
  it("stops the checkout poll when the session ends", async () => {
    const timers = installTimers();
    try {
      apiMock.accountOverview.mockImplementation(respond(AWAITING));
      apiMock.accountRefresh.mockImplementation(respond(AWAITING));
      apiMock.signOut.mockImplementation(respond(SIGNED_OUT));

      const wrapper = await mountSuspended(App, { route: "/account" });
      await flushPromises();
      expect(timers.live.size).toBe(1);

      await wrapper.findAll("button").find((b) => b.text() === "Sign out")!.trigger("click");
      await flushPromises();

      // Sign-out stops the poll: no timer is left to poll the old session.
      expect(timers.live.size).toBe(0);
      wrapper.unmount();
    } finally {
      timers.restore();
    }
  });

  // SC-62: the session is kept, and the page says sign-in could not be reached; the person
  // can try again later.
  it("keeps the session and says sign-in is unreachable", async () => {
    const unreachable = { ...SIGNED_IN, sign_in_unreachable: true };
    apiMock.accountOverview.mockImplementation(respond(unreachable));
    apiMock.accountRefresh.mockImplementation(respond(unreachable));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    expect(wrapper.text()).toContain("Can't reach sign-in. Your session is kept; try again in a moment.");
    expect(wrapper.text()).toContain("Account acc-1");
    expect(wrapper.findAll("button").some((b) => b.text() === "Sign out")).toBe(true);
    wrapper.unmount();
  });

  // No identity section: the person is told sign-in is not set up, and no button pretends it
  // could work.
  it("says sign-in is not set up without offering the button", async () => {
    const notConfigured = { ...SIGNED_OUT, identity: { state: "not_configured" } };
    apiMock.accountOverview.mockImplementation(respond(notConfigured));
    apiMock.accountRefresh.mockImplementation(respond(notConfigured));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    expect(wrapper.text()).toContain("Sign-in is not set up yet.");
    expect(wrapper.findAll("button").some((b) => b.text() === "Sign in")).toBe(false);
    wrapper.unmount();
  });

  // Persian: the session words are first-class and the document reads right to left.
  it("renders the sign-in words in Persian", async () => {
    const settings = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const fa = settings.findAll("button[role='radio']").find((r) => r.text() === "فارسی");
    expect(fa).toBeDefined();
    await fa!.trigger("click");
    await flushPromises();
    settings.unmount();

    apiMock.accountOverview.mockImplementation(respond(SIGNED_OUT));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_OUT));
    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    expect(document.documentElement.dir).toBe("rtl");
    expect(wrapper.text()).toContain("به حساب وارد نشده‌اید.");
    expect(wrapper.text()).toContain(
      "نشست شما در مخزن اعتبارنامهٔ این رایانه نگه داشته می‌شود و پس از راه‌اندازی دوباره باقی می‌ماند.",
    );
    expect(wrapper.findAll("button").some((b) => b.text() === "ورود")).toBe(true);
    wrapper.unmount();

    // Leave the language as the rest of this file expects it.
    const restore = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const en = restore.findAll("button[role='radio']").find((r) => r.text() === "English");
    expect(en).toBeDefined();
    await en!.trigger("click");
    await flushPromises();
    restore.unmount();
  });

  it("shows the pass, balance, freshness and top-up limits from the snapshot", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("Account acc-1");
    expect(text).toContain("Active, 3 days left");
    expect(text).toContain("as of 30 s ago");
    expect(text).toContain("Balance $5.00");
    expect(text).toContain("Between $5.00 and $100.00");
    expect(text).toContain("1 month");
    expect(text).toContain("$5.00");
    expect(text).toContain("3 months");
    // SC-16: a plan whose gateway price is not the owner's shows no amount and no Buy.
    expect(text).not.toContain("$12.00");

    const buy = wrapper.findAll(".plan button");
    expect(buy).toHaveLength(2);
    expect((buy[0]!.element as HTMLButtonElement).disabled).toBe(false);
    expect((buy[1]!.element as HTMLButtonElement).disabled).toBe(true);
    // SC-65: only a sales switch reads "not offered yet"; a price that differs keeps the
    // plain "not offered".
    expect(buy[1]!.text()).toBe("Not offered");

    wrapper.unmount();
  });

  // SC-13/FR-PAY-7: a refund or dispute can leave the balance below zero. It reads with its
  // minus (never clamped to zero), with the top-up hint beside it; a positive balance shows no
  // hint. The hint asks for a top-up, never a pass: a pass buys no credit.
  it("shows a negative balance with its minus and the top-up hint, and none when positive", async () => {
    apiMock.accountOverview.mockImplementation(respond(NEGATIVE_BALANCE));
    apiMock.accountRefresh.mockImplementation(respond(NEGATIVE_BALANCE));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const balance = wrapper.findAll("p").find((p) => p.text().startsWith("Balance "))!;
    expect(balance.text()).toBe(`Balance ${formatMicroUsd("en", -2_500_000)}`);
    expect(balance.text()).toMatch(/-\$/);

    const hint = wrapper.findAll("p").find((p) => p.text() === "Top up to use these models again")!;
    expect(hint).toBeDefined();
    // The hint sits with the credit card, where the balance is, not in the activity list.
    expect(hint.element.closest("section.card")!.textContent).toContain("Credit");
    expect(hint.element.closest(".activity-card")).toBeNull();
    wrapper.unmount();

    // Persian: the same minus and hint, with Persian digits and no Latin digits.
    const settings = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const fa = settings.findAll("button[role='radio']").find((r) => r.text() === "فارسی");
    expect(fa).toBeDefined();
    await fa!.trigger("click");
    await flushPromises();
    settings.unmount();

    const persian = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    const faBalance = persian.findAll("p").find((p) => p.text().includes("موجودی"))!;
    expect(faBalance.text()).toBe(`موجودی ${formatMicroUsd("fa", -2_500_000)}`);
    expect(faBalance.text()).toMatch(/[−-]/);
    expect(faBalance.text()).toMatch(/[۰-۹]/);
    expect(faBalance.text()).not.toMatch(/\d/);
    const faHint = persian.findAll("p").find((p) => p.text() === "برای استفادهٔ دوباره از این مدل‌ها، اعتبار خود را افزایش دهید")!;
    expect(faHint).toBeDefined();
    persian.unmount();

    // Leave the language as the rest of this file expects it.
    const restore = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const en = restore.findAll("button[role='radio']").find((r) => r.text() === "English");
    expect(en).toBeDefined();
    await en!.trigger("click");
    await flushPromises();
    restore.unmount();

    // Only a debt shows the hint: a positive balance, exactly zero and an unknown balance all
    // read without it. A `remaining <= 0` test or an unknown read as a debt fails here.
    for (const [snapshot, line] of [
      [SIGNED_IN, `Balance ${formatMicroUsd("en", 5_000_000)}`],
      [ZERO_BALANCE, `Balance ${formatMicroUsd("en", 0)}`],
      [UNKNOWN_CREDIT, "Balance unknown"],
    ] as const) {
      apiMock.accountOverview.mockImplementation(respond(snapshot));
      apiMock.accountRefresh.mockImplementation(respond(snapshot));
      const view = await mountSuspended(App, { route: "/account" });
      await flushPromises();
      expect(view.text()).toContain(line);
      expect(view.text()).not.toContain("Top up to use these models again");
      view.unmount();
    }
  });

  it("shows the allowance as a share and its reset date, never the dollar figures", async () => {
    apiMock.accountOverview.mockImplementation(respond(WITH_ALLOWANCE));
    apiMock.accountRefresh.mockImplementation(respond(WITH_ALLOWANCE));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const line = wrapper
      .findAll("p")
      .map((p) => p.text())
      .find((text) => text.includes("of the allowance used"));
    expect(line).toBeDefined();
    expect(line).toContain("45% of the allowance used");
    expect(line).toContain(formatDate("en", 1_800_000_000));
    expect(line).not.toContain("$");

    wrapper.unmount();
  });

  it("shows the reset date in the Persian calendar and digits", async () => {
    // The language is shared state; switch it through the Settings page, as a person would.
    const settings = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const fa = settings.findAll("button[role='radio']").find((r) => r.text() === "فارسی");
    expect(fa).toBeDefined();
    await fa!.trigger("click");
    await flushPromises();
    settings.unmount();

    apiMock.accountOverview.mockImplementation(respond(WITH_ALLOWANCE));
    apiMock.accountRefresh.mockImplementation(respond(WITH_ALLOWANCE));
    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const line = wrapper
      .findAll("p")
      .map((p) => p.text())
      .find((text) => text.includes("از سهم"));
    expect(line).toBeDefined();
    expect(line).toContain(formatPercent("fa", 0.45));
    expect(line).toContain(formatDate("fa", 1_800_000_000));
    expect(line).toMatch(/[۰-۹]/);
    expect(line).not.toMatch(/\d/);
    expect(line).not.toContain("2027");
    wrapper.unmount();

    // Leave the language as the rest of this file expects it.
    const restore = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const en = restore.findAll("button[role='radio']").find((r) => r.text() === "English");
    expect(en).toBeDefined();
    await en!.trigger("click");
    await flushPromises();
    restore.unmount();
  });

  it("renders an awaiting attempt with its reference and reopens it", async () => {
    apiMock.accountOverview.mockImplementation(respond(AWAITING));
    apiMock.accountRefresh.mockImplementation(respond(AWAITING));
    apiMock.resumePurchase.mockImplementation(respond(AWAITING.attempts[0]));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    expect(wrapper.text()).toContain("Waiting for payment in your browser");
    expect(wrapper.text()).toContain("Reference sess-42");

    const reopen = wrapper.findAll("button").find((b) => b.text() === "Open payment page again");
    expect(reopen).toBeDefined();
    await reopen!.trigger("click");
    await flushPromises();
    expect(apiMock.resumePurchase).toHaveBeenCalledWith("att-1");

    wrapper.unmount();
  });

  // SC-06: a failed delayed payment reads as failed, keeps its reference, and offers no
  // "open the payment page again" — a new purchase is the next step.
  it("shows a failed delayed payment with its reference and no reopen", async () => {
    apiMock.accountOverview.mockImplementation(respond(FAILED));
    apiMock.accountRefresh.mockImplementation(respond(FAILED));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    expect(wrapper.text()).toContain("The payment did not go through.");
    expect(wrapper.text()).toContain("Reference sess-43");
    expect(wrapper.findAll("button").some((b) => b.text() === "Open payment page again")).toBe(false);

    wrapper.unmount();
  });

  it("shows unknown credit and a creating retry when the top-up is not offered", async () => {
    apiMock.accountOverview.mockImplementation(respond(NO_TOP_UP));
    apiMock.accountRefresh.mockImplementation(respond(NO_TOP_UP));
    apiMock.resumePurchase.mockImplementation(respond(NO_TOP_UP.attempts[0]));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("Balance unknown");
    expect(text).toContain("Credit $12.00");
    expect(text).toContain("Preparing the payment page…");
    expect(text).toContain("Reference att-2");

    const topUp = wrapper.find("form.field-row button[type='submit']");
    expect((topUp.element as HTMLButtonElement).disabled).toBe(true);
    expect(topUp.text()).toBe("Not offered yet");

    const retry = wrapper.findAll("button").find((b) => b.text() === "Try again");
    expect(retry).toBeDefined();
    await retry!.trigger("click");
    await flushPromises();
    expect(apiMock.resumePurchase).toHaveBeenCalledWith("att-2");

    wrapper.unmount();
  });

  it("says the payment settings are invalid, with the moved-prices words and no raw code", async () => {
    apiMock.accountOverview.mockImplementation(respond(INVALID_PAYMENTS));
    apiMock.accountRefresh.mockImplementation(respond(INVALID_PAYMENTS));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("Payment settings are invalid.");
    // Review Focus 4: the person is told which keys to remove.
    expect(text).toContain(
      "Prices now come from the payment gateway. Remove `plan_prices` and `top_up_product` from the settings file.",
    );
    expect(text).not.toContain("prices_moved_to_gateway");
    const buy = wrapper.findAll(".plan button");
    expect((buy[0]!.element as HTMLButtonElement).disabled).toBe(true);

    wrapper.unmount();
  });

  it("shows the moved-prices reason in Persian, never the raw code", async () => {
    apiMock.setupInfo.mockResolvedValue(SETUP);
    apiMock.accountOverview.mockImplementation(respond(INVALID_PAYMENTS));
    apiMock.accountRefresh.mockImplementation(respond(INVALID_PAYMENTS));

    // The language is shared state; switch it through the Settings page, as a person would.
    const settings = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const fa = settings.findAll("button[role='radio']").find((r) => r.text() === "فارسی");
    expect(fa).toBeDefined();
    await fa!.trigger("click");
    await flushPromises();
    settings.unmount();

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("قیمت‌ها اکنون از درگاه پرداخت می‌آیند. `plan_prices` و `top_up_product` را از فایل تنظیمات حذف کنید.");
    expect(text).not.toContain("prices_moved_to_gateway");
    wrapper.unmount();

    // The language is shared state; leave it as the rest of this file expects it.
    const restore = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const en = restore.findAll("button[role='radio']").find((r) => r.text() === "English");
    expect(en).toBeDefined();
    await en!.trigger("click");
    await flushPromises();
    restore.unmount();
  });

  it("polls an awaiting purchase every five seconds and stops on unmount", async () => {
    const timers = installTimers();
    try {
      apiMock.accountOverview.mockImplementation(respond(AWAITING));
      apiMock.accountRefresh.mockImplementation(respond(AWAITING));
      apiMock.pollPurchase.mockImplementation(respond(AWAITING.attempts[0]));

      const wrapper = await mountSuspended(App, { route: "/account" });
      await flushPromises();

      expect(timers.delay).toBe(5000);
      expect(timers.live.size).toBe(1);
      expect(apiMock.pollPurchase).not.toHaveBeenCalled();

      timers.tick();
      await flushPromises();
      expect(apiMock.pollPurchase).toHaveBeenCalledWith("att-1");

      const live = [...timers.live];
      wrapper.unmount();
      expect(timers.live.size).toBe(0);
      for (const id of live) expect(timers.cleared).toContain(id);
    } finally {
      timers.restore();
    }
  });

  it("re-arms on a fresh snapshot and stops once the payment is confirmed", async () => {
    const timers = installTimers();
    try {
      let current: typeof AWAITING | typeof CONFIRMED = AWAITING;
      apiMock.accountOverview.mockImplementation(() => Promise.resolve(fresh(current)));
      apiMock.accountRefresh.mockImplementation(() => Promise.resolve(fresh(current)));
      apiMock.pollPurchase.mockImplementation(() => Promise.resolve(fresh(current.attempts[0]!)));

      const wrapper = await mountSuspended(App, { route: "/account" });
      await flushPromises();

      expect(timers.live.size).toBe(1);
      const first = [...timers.live][0]!;

      // A refresh brings a fresh snapshot while awaiting: the old timer is replaced.
      const refresh = wrapper.findAll("button").find((b) => b.text() === "Refresh")!;
      await refresh.trigger("click");
      await flushPromises();
      expect(timers.cleared).toContain(first);
      expect(timers.live.size).toBe(1);
      const second = [...timers.live][0]!;
      expect(second).not.toBe(first);

      // The poll's reload still awaits: the timer is renewed after the poll.
      timers.tick();
      await flushPromises();
      expect(apiMock.pollPurchase).toHaveBeenCalledWith("att-1");
      expect(timers.cleared).toContain(second);
      expect(timers.live.size).toBe(1);
      const third = [...timers.live][0]!;

      // The payment confirms: no awaiting attempt remains, so polling stops for good.
      current = CONFIRMED;
      timers.tick();
      await flushPromises();
      expect(apiMock.pollPurchase).toHaveBeenCalledTimes(2);
      expect(timers.cleared).toContain(third);
      expect(timers.live.size).toBe(0);

      // Unmounting with no live timer schedules no further poll.
      const clears = timers.cleared.length;
      wrapper.unmount();
      expect(timers.cleared.length).toBe(clears);
      expect(timers.live.size).toBe(0);
    } finally {
      timers.restore();
    }
  });

  // A failed read is unknown with the last read's age, never "no activity": an empty list
  // would tell the person there is nothing when the app does not know (T2.3).
  it("reads the activity as unknown with the last read's age, never empty", async () => {
    apiMock.accountOverview.mockImplementation(respond(NO_AGE));
    apiMock.accountRefresh.mockImplementation(respond(NO_AGE));
    apiMock.accountActivity.mockResolvedValue({ state: "unknown", entries: [], next_cursor: null, age_secs: 300 });

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("Activity unknown");
    expect(text).toContain("as of 5 min ago");
    expect(text).not.toContain("No activity recorded yet.");
    expect(wrapper.find("ul.activity").exists()).toBe(false);
    wrapper.unmount();

    // A read that never succeeded has no age to report, and still does not read as empty.
    apiMock.accountActivity.mockResolvedValue({ state: "unknown", entries: [], next_cursor: null, age_secs: null });
    const never = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    expect(never.text()).toContain("Activity unknown");
    expect(never.text()).not.toContain("as of");
    expect(never.text()).not.toContain("No activity recorded yet.");
    never.unmount();
  });

  // The amount is signed as the server's ledger has it: a usage day is negative, and the
  // sign survives in both languages, with the locale's digits and minus.
  it("shows a negative amount with its sign in both languages", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const english = wrapper.findAll(".activity .amount")[0]!;
    expect(english.text()).toBe(formatMicroUsd("en", -1_500_000));
    expect(english.text()).toMatch(/^-/);
    wrapper.unmount();

    // The language is shared state; switch it through the Settings page, as a person would.
    const settings = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const fa = settings.findAll("button[role='radio']").find((r) => r.text() === "فارسی");
    expect(fa).toBeDefined();
    await fa!.trigger("click");
    await flushPromises();
    settings.unmount();

    const persian = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    const amount = persian.findAll(".activity .amount")[0]!;
    expect(amount.text()).toBe(formatMicroUsd("fa", -1_500_000));
    expect(amount.text()).toMatch(/[−-]/);
    expect(amount.text()).toMatch(/[۰-۹]/);
    expect(amount.text()).not.toMatch(/\d/);
    persian.unmount();

    // Leave the language as the rest of this file expects it.
    const restore = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const en = restore.findAll("button[role='radio']").find((r) => r.text() === "English");
    expect(en).toBeDefined();
    await en!.trigger("click");
    await flushPromises();
    restore.unmount();
  });

  // T2.3 covered usage days and top-ups; a reversal row (SC-13, SC-14) renders with its kind
  // in words and the server's sign: the refund and the lost dispute debit, the won dispute
  // restores. The same words and signs in Persian.
  it("renders reversal rows with their kind words and signs", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));
    apiMock.accountActivity.mockImplementation(respond(REVERSAL_PAGE));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const rows = wrapper.findAll(".activity li");
    expect(rows).toHaveLength(3);
    expect(rows[0]!.text()).toContain("Refund");
    expect(rows[0]!.find(".amount").text()).toBe(formatMicroUsd("en", -2_500_000));
    expect(rows[0]!.find(".amount").text()).toMatch(/^-/);
    expect(rows[1]!.text()).toContain("Dispute withdrawal");
    expect(rows[1]!.find(".amount").text()).toBe(formatMicroUsd("en", -5_000_000));
    expect(rows[1]!.find(".amount").text()).toMatch(/^-/);
    expect(rows[2]!.text()).toContain("Dispute reinstated");
    expect(rows[2]!.find(".amount").text()).toBe(formatMicroUsd("en", 5_000_000));
    wrapper.unmount();

    // The language is shared state; switch it through the Settings page, as a person would.
    const settings = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const fa = settings.findAll("button[role='radio']").find((r) => r.text() === "فارسی");
    expect(fa).toBeDefined();
    await fa!.trigger("click");
    await flushPromises();
    settings.unmount();

    const persian = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    const faRows = persian.findAll(".activity li");
    expect(faRows).toHaveLength(3);
    expect(faRows[0]!.text()).toContain("بازپرداخت");
    expect(faRows[0]!.find(".amount").text()).toBe(formatMicroUsd("fa", -2_500_000));
    expect(faRows[0]!.find(".amount").text()).toMatch(/[−-]/);
    expect(faRows[0]!.find(".amount").text()).toMatch(/[۰-۹]/);
    expect(faRows[0]!.find(".amount").text()).not.toMatch(/\d/);
    expect(faRows[1]!.text()).toContain("برداشت وجه در پی اختلاف");
    expect(faRows[1]!.find(".amount").text()).toBe(formatMicroUsd("fa", -5_000_000));
    expect(faRows[1]!.find(".amount").text()).toMatch(/[−-]/);
    expect(faRows[1]!.find(".amount").text()).toMatch(/[۰-۹]/);
    expect(faRows[1]!.find(".amount").text()).not.toMatch(/\d/);
    // The won dispute restores: its Persian word, and an amount with no minus.
    expect(faRows[2]!.text()).toContain("بازگرداندن وجه اختلاف");
    expect(faRows[2]!.find(".amount").text()).toBe(formatMicroUsd("fa", 5_000_000));
    expect(faRows[2]!.find(".amount").text()).not.toMatch(/[−-]/);
    expect(faRows[2]!.find(".amount").text()).toMatch(/[۰-۹]/);
    expect(faRows[2]!.find(".amount").text()).not.toMatch(/\d/);
    persian.unmount();

    // Leave the language as the rest of this file expects it.
    const restore = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const en = restore.findAll("button[role='radio']").find((r) => r.text() === "English");
    expect(en).toBeDefined();
    await en!.trigger("click");
    await flushPromises();
    restore.unmount();
  });

  // The list follows the document's right-to-left direction in Persian, with Persian words
  // and digits. The document is the closest direction ancestor: the list itself adds none.
  it("renders the activity list right to left in Persian", async () => {
    const settings = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const fa = settings.findAll("button[role='radio']").find((r) => r.text() === "فارسی");
    expect(fa).toBeDefined();
    await fa!.trigger("click");
    await flushPromises();
    settings.unmount();

    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    // The panel sets the document direction from the language; the list adds no direction
    // of its own, so it inherits the right-to-left layout.
    expect(document.documentElement.dir).toBe("rtl");
    const list = wrapper.find("ul.activity");
    expect(list.exists()).toBe(true);
    expect(list.attributes("dir")).toBeUndefined();

    const text = list.text();
    expect(text).toContain("مصرف روزانه");
    expect(text).toContain("شارژ اعتبار");
    expect(wrapper.findAll(".activity .when")[0]!.text()).toMatch(/[۰-۹]/);
    expect(wrapper.findAll(".activity .amount")[0]!.text()).not.toMatch(/\d/);
    wrapper.unmount();

    // Leave the language as the rest of this file expects it.
    const restore = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const en = restore.findAll("button[role='radio']").find((r) => r.text() === "English");
    expect(en).toBeDefined();
    await en!.trigger("click");
    await flushPromises();
    restore.unmount();
  });

  // The fixture's cursor pages older rows: "Load more" asks with it and appends, newest first.
  it("loads the older page with the cursor and appends it", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));
    apiMock.accountActivity.mockImplementation((cursor: string | null) =>
      Promise.resolve(fresh(cursor === "cur-2" ? ACTIVITY_PAGE_OLDER : ACTIVITY_PAGE)),
    );

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    expect(apiMock.accountActivity).toHaveBeenNthCalledWith(1, null);
    expect(wrapper.findAll(".activity li")).toHaveLength(2);
    const more = wrapper.findAll("button").find((b) => b.text() === "Load more");
    expect(more).toBeDefined();
    await more!.trigger("click");
    await flushPromises();

    expect(apiMock.accountActivity).toHaveBeenLastCalledWith("cur-2");
    const rows = wrapper.findAll(".activity li");
    expect(rows).toHaveLength(3);
    expect(rows[0]!.text()).toContain("Usage");
    expect(rows[2]!.text()).toContain("Cloud pass purchase");
    // The route has its own span: assert its word, not a substring of the kind's words.
    expect(rows[2]!.find(".muted.small").text()).toBe("Cloud pass");
    // The older page has no cursor, so there is nothing more to load.
    expect(wrapper.findAll("button").some((b) => b.text() === "Load more")).toBe(false);
    wrapper.unmount();
  });

  // A rejected older page keeps the rows on screen and offers another try, rather than
  // wiping the list or pretending it is unknown.
  it("keeps the rows and offers a retry when loading more fails", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));
    apiMock.accountActivity.mockImplementationOnce(respond(ACTIVITY_PAGE)).mockRejectedValueOnce({ code: "unreachable" });

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    expect(wrapper.findAll(".activity li")).toHaveLength(2);

    const more = () => wrapper.findAll("button").find((b) => b.text() === "Load more");
    await more()!.trigger("click");
    await flushPromises();
    expect(apiMock.accountActivity).toHaveBeenLastCalledWith("cur-2");
    expect(wrapper.findAll(".activity li")).toHaveLength(2);
    expect(wrapper.text()).toContain("The rest of the list could not be loaded. Try again.");
    expect(more()).toBeDefined();
    wrapper.unmount();
  });

  // The older page's "unknown" answer is exercised on its own, with nothing failed before:
  // it keeps the rows and shows the retry line, and the cursor stays for another try.
  it("keeps the rows when an older page answers unknown", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));
    apiMock.accountActivity
      .mockImplementationOnce(respond(ACTIVITY_PAGE))
      .mockResolvedValueOnce({ state: "unknown", entries: [], next_cursor: null, age_secs: 5 });

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    expect(wrapper.text()).not.toContain("The rest of the list could not be loaded. Try again.");

    const more = wrapper.findAll("button").find((b) => b.text() === "Load more");
    expect(more).toBeDefined();
    await more!.trigger("click");
    await flushPromises();

    expect(wrapper.findAll(".activity li")).toHaveLength(2);
    expect(wrapper.text()).toContain("The rest of the list could not be loaded. Try again.");
    expect(wrapper.findAll("button").some((b) => b.text() === "Load more")).toBe(true);
    wrapper.unmount();
  });

  // A failed first page reports the last successful read's age as it is now, not the age it
  // had when the response arrived. The same age is in Persian digits in Persian.
  it("ages the last successful read when a refresh's activity read rejects", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    try {
      const start = new Date("2026-12-10T08:00:00Z");
      vi.setSystemTime(start);

      apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
      apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));
      apiMock.accountActivity.mockImplementationOnce(respond(ACTIVITY_PAGE)).mockRejectedValueOnce({ code: "unreachable" });

      const wrapper = await mountSuspended(App, { route: "/account" });
      await flushPromises();
      expect(wrapper.findAll(".activity li")).toHaveLength(2);

      // Two minutes after the successful read, Refresh's activity read rejects.
      vi.setSystemTime(new Date(start.getTime() + 120_000));
      await wrapper.findAll("button").find((b) => b.text() === "Refresh")!.trigger("click");
      await flushPromises();

      expect(wrapper.text()).toContain("Activity unknown");
      expect(wrapper.text()).toContain("as of 2 min ago");
      expect(wrapper.find("ul.activity").exists()).toBe(false);
      wrapper.unmount();

      // The same in Persian, with Persian digits.
      const settings = await mountSuspended(App, { route: "/settings" });
      await flushPromises();
      const fa = settings.findAll("button[role='radio']").find((r) => r.text() === "فارسی");
      expect(fa).toBeDefined();
      await fa!.trigger("click");
      await flushPromises();
      settings.unmount();

      vi.setSystemTime(start);
      apiMock.accountActivity.mockImplementationOnce(respond(ACTIVITY_PAGE)).mockRejectedValueOnce({ code: "unreachable" });
      const persian = await mountSuspended(App, { route: "/account" });
      await flushPromises();

      vi.setSystemTime(new Date(start.getTime() + 120_000));
      await persian.findAll("button").find((b) => b.text() === "به‌روزرسانی")!.trigger("click");
      await flushPromises();

      const text = persian.text();
      expect(text).toContain("فعالیت نامعلوم");
      expect(text).toContain("مربوط به ۲ دقیقه پیش");
      persian.unmount();

      // Leave the language as the rest of this file expects it.
      const restore = await mountSuspended(App, { route: "/settings" });
      await flushPromises();
      const en = restore.findAll("button[role='radio']").find((r) => r.text() === "English");
      expect(en).toBeDefined();
      await en!.trigger("click");
      await flushPromises();
      restore.unmount();
    } finally {
      vi.useRealTimers();
    }
  });

  // The wall clock can step back (NTP, a manual change, a time-zone shift): the advanced age
  // is clamped at zero, never shown negative.
  it("clamps the advanced age when the clock steps back", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    try {
      const start = new Date("2026-12-10T08:00:00Z");
      vi.setSystemTime(start);
      apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
      apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));
      apiMock.accountActivity.mockImplementationOnce(respond(ACTIVITY_PAGE)).mockRejectedValueOnce({ code: "unreachable" });

      const wrapper = await mountSuspended(App, { route: "/account" });
      await flushPromises();

      // Test-utils' `trigger` pre-stamps the event with `_vts`, and Vue's invoker skips an
      // event already carrying one while the fake clock is behind the listener's attachment
      // time; a real click carries no `_vts`. Dispatch natively while the clock is ahead, then
      // step it back before the activity read's rejection is handled.
      vi.setSystemTime(new Date(start.getTime() + 1_000));
      const refresh = wrapper.findAll("button").find((b) => b.text() === "Refresh")!;
      refresh.element.dispatchEvent(new MouseEvent("click"));
      vi.setSystemTime(new Date(start.getTime() - 3_600_000));
      await flushPromises();
      expect(apiMock.accountRefresh).toHaveBeenCalledTimes(2);
      expect(apiMock.accountActivity).toHaveBeenCalledTimes(2);

      expect(wrapper.text()).toContain("Activity unknown");
      expect(wrapper.text()).toContain("as of 0 s ago");
      expect(wrapper.text()).not.toContain("as of -");
      wrapper.unmount();

      // The same in Persian: zero, not a negative age, in Persian digits.
      const settings = await mountSuspended(App, { route: "/settings" });
      await flushPromises();
      const fa = settings.findAll("button[role='radio']").find((r) => r.text() === "فارسی");
      await fa!.trigger("click");
      await flushPromises();
      settings.unmount();

      vi.setSystemTime(start);
      apiMock.accountActivity.mockImplementationOnce(respond(ACTIVITY_PAGE)).mockRejectedValueOnce({ code: "unreachable" });
      const persian = await mountSuspended(App, { route: "/account" });
      await flushPromises();

      vi.setSystemTime(new Date(start.getTime() + 1_000));
      persian.findAll("button").find((b) => b.text() === "به‌روزرسانی")!.element.dispatchEvent(new MouseEvent("click"));
      vi.setSystemTime(new Date(start.getTime() - 3_600_000));
      await flushPromises();

      const card = persian.find(".activity-card").text();
      expect(card).toContain("فعالیت نامعلوم");
      expect(card).toContain("مربوط به ۰ ثانیه پیش");
      expect(card).not.toMatch(/[-−]\s?[۰-۹]/);
      persian.unmount();

      // Leave the language as the rest of this file expects it.
      const restore = await mountSuspended(App, { route: "/settings" });
      await flushPromises();
      const en = restore.findAll("button[role='radio']").find((r) => r.text() === "English");
      await en!.trigger("click");
      await flushPromises();
      restore.unmount();
    } finally {
      vi.useRealTimers();
    }
  });

  // A first read that fails with no earlier success is unknown with no age to report.
  it("reads unknown with no age when the first activity read fails", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));
    apiMock.accountActivity.mockRejectedValue({ code: "unreachable" });

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const card = wrapper.find(".activity-card");
    expect(card.exists()).toBe(true);
    expect(card.text()).toContain("Activity unknown");
    expect(card.text()).not.toContain("as of");
    expect(wrapper.find("ul.activity").exists()).toBe(false);
    wrapper.unmount();
  });

  // A server that answered with no rows is a real empty list, not an unknown one.
  it("says there is no activity when the server reports an empty list", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));
    apiMock.accountActivity.mockResolvedValue({ state: "known", entries: [], next_cursor: null, age_secs: 0 });

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    expect(wrapper.find(".activity-card").exists()).toBe(true);
    expect(wrapper.text()).toContain("No activity recorded yet.");
    expect(wrapper.find("ul.activity").exists()).toBe(false);
    wrapper.unmount();
  });

  // A row shows its date, kind in words, route and reference where the server sent them.
  it("shows each activity row's kind, route and reference", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const rows = wrapper.findAll(".activity li");
    expect(rows).toHaveLength(2);
    const usage = rows[0]!.text();
    expect(usage).toContain("Usage");
    expect(usage).toContain("Reference usage_42");
    expect(usage).toContain(formatDate("en", 1_799_000_000));
    // The route and the cause each have their own span; the route word is not hidden inside
    // the kind's words.
    expect(rows[0]!.findAll(".muted.small").map((span) => span.text())).toEqual(["Credit", "Reference usage_42"]);

    const topUp = rows[1]!.text();
    expect(topUp).toContain("Credit top-up");
    expect(topUp).toContain("$5.00");
    // No route and no cause: neither span exists.
    expect(rows[1]!.findAll(".muted.small")).toHaveLength(0);
    wrapper.unmount();
  });

  // The activity read starts from either snapshot path: an overview failure must not leave
  // the card on "Loading…" when the page's other read succeeds.
  it("starts the activity read when only the refresh succeeds", async () => {
    apiMock.accountOverview.mockRejectedValue({ code: "internal" });
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    expect(apiMock.accountActivity).toHaveBeenCalledWith(null);
    expect(wrapper.findAll(".activity li")).toHaveLength(2);
    wrapper.unmount();
  });

  // A refresh that races an in-flight load-more wins: the older page's late answer is stale
  // and must not append to the fresh list.
  it("ignores a load-more that a refresh has superseded", async () => {
    let resolveOlder!: (page: unknown) => void;
    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_IN));
    apiMock.accountActivity
      .mockImplementationOnce(respond(ACTIVITY_PAGE))
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveOlder = resolve;
          }),
      )
      .mockImplementation(respond(ACTIVITY_PAGE));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    const more = () => wrapper.findAll("button").find((b) => b.text() === "Load more");
    await more()!.trigger("click");

    // Refresh while the older page is still in flight; it answers with the newest page.
    await wrapper.findAll("button").find((b) => b.text() === "Refresh")!.trigger("click");
    await flushPromises();

    resolveOlder({ state: "known", entries: ACTIVITY_PAGE_OLDER.entries, next_cursor: null, age_secs: 0 });
    await flushPromises();

    const rows = wrapper.findAll(".activity li");
    expect(rows).toHaveLength(2);
    expect(rows[0]!.text()).toContain("Usage");
    wrapper.unmount();
  });

  // SC-65: a paid route's sales switched off reads "not offered yet" on its plans (inactive
  // or missing price); any other not-offered reason keeps the plain "not offered". The same
  // distinction is rendered in Persian, with Persian words.
  it("plans_of_a_route_with_sales_off_read_not_offered", async () => {
    apiMock.accountOverview.mockImplementation(respond(SALES_OFF));
    apiMock.accountRefresh.mockImplementation(respond(SALES_OFF));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    expect(wrapper.findAll(".plan button").map((button) => button.text())).toEqual([
      "Not offered yet",
      "Not offered yet",
      "Not offered",
      "Not offered",
      "Not offered",
    ]);
    wrapper.unmount();

    // The language is shared state; switch it through the Settings page, as a person would.
    const settings = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const fa = settings.findAll("button[role='radio']").find((r) => r.text() === "فارسی");
    expect(fa).toBeDefined();
    await fa!.trigger("click");
    await flushPromises();
    settings.unmount();

    const persian = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    expect(persian.findAll(".plan button").map((button) => button.text())).toEqual([
      "هنوز ارائه نمی‌شود",
      "هنوز ارائه نمی‌شود",
      "ارائه نمی‌شود",
      "ارائه نمی‌شود",
      "ارائه نمی‌شود",
    ]);
    persian.unmount();

    // Leave the language as the rest of this file expects it.
    const restore = await mountSuspended(App, { route: "/settings" });
    await flushPromises();
    const en = restore.findAll("button[role='radio']").find((r) => r.text() === "English");
    expect(en).toBeDefined();
    await en!.trigger("click");
    await flushPromises();
    restore.unmount();
  });

  it("says that the first read failed, and reads again when asked", async () => {
    apiMock.accountOverview.mockRejectedValueOnce(new Error("no answer"));
    apiMock.accountRefresh.mockRejectedValue(new Error("no answer"));
    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    expect(wrapper.find("[role='alert']").text()).toContain("not answering");

    apiMock.accountOverview.mockImplementation(respond(SIGNED_OUT));
    await wrapper.findAll("button").find((button) => button.text() === "Try again")!.trigger("click");
    await flushPromises();
    expect(wrapper.find("h1").exists()).toBe(true);
    wrapper.unmount();
  });

  it("opens with what this computer knows when the server does not answer", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_IN));
    apiMock.accountRefresh.mockRejectedValue(new Error("offline"));
    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();
    expect(wrapper.find("h1").exists()).toBe(true);
    wrapper.unmount();
  });

  it("shows the ceiling in the reader's digits", async () => {
    apiMock.setupInfo.mockResolvedValue({ ...SETUP, language: "fa" });
    apiMock.spendingState.mockResolvedValue({
      period: "weekly", limit_micro: 12_500_000, spent_micro: 0, spend_known: true, unknown_count: 0, resets_at: 1_798_000_000,
    });
    const wrapper = await mountSuspended(App, { route: "/account" });
    useState<string>("lang").value = "fa";
    await flushPromises();
    expect((wrapper.find(".spending-card input").element as HTMLInputElement).value).toBe("۱۲٫۵۰");
    useState<string>("lang").value = "en";
    await flushPromises();
    wrapper.unmount();
  });
});
