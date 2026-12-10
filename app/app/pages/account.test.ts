import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
import { formatDate, formatPercent } from "~/lib/i18n";
import App from "~/app.vue";

// The pages reach the Tauri commands only through `~/lib/api`; this mock stands in for the
// IPC bridge, so the test proves the page's rendering and wiring, not Tauri.
const apiMock = vi.hoisted(() => ({
  accountOverview: vi.fn(),
  accountRefresh: vi.fn(),
  buyPlan: vi.fn(),
  topUp: vi.fn(),
  pollPurchase: vi.fn(),
  resumePurchase: vi.fn(),
  setupInfo: vi.fn(),
  setLanguage: vi.fn(),
}));

vi.mock("~/lib/api", () => ({
  api: {
    accountOverview: apiMock.accountOverview,
    accountRefresh: apiMock.accountRefresh,
    buyPlan: apiMock.buyPlan,
    topUp: apiMock.topUp,
    pollPurchase: apiMock.pollPurchase,
    resumePurchase: apiMock.resumePurchase,
    setupInfo: apiMock.setupInfo,
    setLanguage: apiMock.setLanguage,
  },
  errorCode: () => "internal",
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
  language: "en",
};

const SIGNED_OUT = {
  signed_in: false,
  account_id: null,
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
});

describe("Account", () => {
  it("asks for sign-in and disables buying with the reasons shown", async () => {
    apiMock.accountOverview.mockImplementation(respond(SIGNED_OUT));
    apiMock.accountRefresh.mockImplementation(respond(SIGNED_OUT));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    const text = wrapper.text();
    expect(text).toContain("Signing in is not available in this version yet.");
    expect(text).toContain("Payment is not set up yet.");

    const buy = wrapper.findAll(".plan button");
    expect(buy).toHaveLength(1);
    expect((buy[0]!.element as HTMLButtonElement).disabled).toBe(true);
    expect(buy[0]!.text()).toBe("Buy");

    const topUp = wrapper.find("form.inline button[type='submit']");
    expect(topUp.exists()).toBe(true);
    expect((topUp.element as HTMLButtonElement).disabled).toBe(true);
    expect(topUp.text()).toBe("Add credit");

    wrapper.unmount();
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
    expect(buy[1]!.text()).toBe("Not offered yet");

    wrapper.unmount();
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

    const topUp = wrapper.find("form.inline button[type='submit']");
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
});
