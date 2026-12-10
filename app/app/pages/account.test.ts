import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushPromises } from "@vue/test-utils";
import { mountSuspended } from "@nuxt/test-utils/runtime";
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
  plans: [{ key: "month", months: 1, price_cents: 500, offered: true }],
  top_up: { min_cents: 500, max_cents: 10_000, offered: true },
  entitlements: {
    time_pass: { state: "unknown" },
    pass_seconds_left: null,
    credits: { state: "unknown" },
    age_secs: null,
  },
  attempts: [],
};

const SIGNED_IN = {
  signed_in: true,
  account_id: "acc-1",
  payments: { state: "configured" },
  plans: [
    { key: "month", months: 1, price_cents: 500, offered: true },
    { key: "quarter", months: 3, price_cents: 1200, offered: false },
  ],
  top_up: { min_cents: 500, max_cents: 10_000, offered: true },
  entitlements: {
    time_pass: { state: "active", expires_at: 1_800_000_000 },
    pass_seconds_left: 259_200,
    credits: { state: "balance", remaining: 5_000_000 },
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

const INVALID_PAYMENTS = { ...SIGNED_IN, payments: { state: "invalid" } };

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
    expect(text).toContain("$12.00");

    const buy = wrapper.findAll(".plan button");
    expect(buy).toHaveLength(2);
    expect((buy[0]!.element as HTMLButtonElement).disabled).toBe(false);
    expect((buy[1]!.element as HTMLButtonElement).disabled).toBe(true);
    expect(buy[1]!.text()).toBe("Not offered yet");

    wrapper.unmount();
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

  it("says the payment settings are invalid", async () => {
    apiMock.accountOverview.mockImplementation(respond(INVALID_PAYMENTS));
    apiMock.accountRefresh.mockImplementation(respond(INVALID_PAYMENTS));

    const wrapper = await mountSuspended(App, { route: "/account" });
    await flushPromises();

    expect(wrapper.text()).toContain("Payment settings are invalid.");
    const buy = wrapper.findAll(".plan button");
    expect((buy[0]!.element as HTMLButtonElement).disabled).toBe(true);

    wrapper.unmount();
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
